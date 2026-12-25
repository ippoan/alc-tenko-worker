//! 点呼簿 (Excel) の振り分けの、営業所ごと・日ごとの最後の実行の記録 (alc-migrations 296 の `tenko_sheet_office_runs`) と、13 時の知らせ
//! (Refs ippoan/alc-app#1214)。**口は運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `GET /tenko/sheet-runs?from=&to=` — 点呼簿の日付 (`YYYY-MM-DD`) の `from` 以上・`to` 以下。
//!   `{"runs": [{"office_id", "sheet_date", "ran_at", "auto_count", "undecided_count", "unknown_count"}]}` (日付の順)
//! - `PUT /tenko/sheet-runs` — 本文 `{"office_id", "sheet_date", "auto_count", "undecided_count", "unknown_count"}` → 204。その営業所の
//!   その日の行を今の時刻で上書きする。営業所 (`tenko_offices`) が無ければ 404。dev 端末からは残さない (204)。
//!   `unknown_count` は車両が分からず、どの営業所の表にも入らない件数
//!
//! **13 時の知らせ** ([`run`]。worker の Cron Trigger [`CRON`]、本番だけ): 過去 3 日 (3 日前が土日祝なら、休みの前の平日まで。
//! 5 日まで。画面の帯と同じ) のうち、まだ振り分けていない日と「要確認」が残っている日を、notify のグループ
//! 「点呼簿の振り分け」([`NOTICE_GROUP`]) の人へ (誰にも届かなければ、着信の知らせと同じ [`crate::phone_calls::NOTICE_GROUP`] の人へ) LINE WORKS で 1 通にして送る。日曜と祝日は送らない (土曜は送る)。
//! 「振り分けた」は、その日が終わった後に実行したとき (当日の実行だけでは、その後の電話が残る)。
//! 本文は営業所ごとに分け、一度でも実行した営業所は、何日実行していなくても載せる。使い始めた日より前は数えない。
//! **どの営業所の記録も無い日も黙らない** (画面で営業所を選ばないと記録は残らない): 印の無い電話が在れば、その件数を知らせる。
//! 車両の分からない件数は、その日の一番新しい実行のものを最後に 1 つにまとめる。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_query`。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, Datelike, Days, NaiveDate, Utc, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::jp_holiday::{holidays, is_weekday};
use crate::phone_calls::{
    self, bad, guard, in_jst, notice_recipients, now, send_to_all, written, Reject, User,
};
use crate::phone_digest::{midnight, tenants, Tenant};
use crate::AppState;

/// 04:00 UTC = 13:00 日本時間 (wrangler.toml の `[triggers]`)。worker の `scheduled` はこの式で分ける
pub const CRON: &str = "0 4 * * *";

/// 知らせる宛先のグループ (alc-app の「LINE WORKS 通知」で選ぶ。alc-notify-worker の `TENKO_SHEET_GROUP` と同じ名前)
pub const NOTICE_GROUP: &str = "点呼簿の振り分け";

#[derive(Debug, Deserialize)]
pub struct Range {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Deserialize)]
pub struct RunInput {
    pub office_id: Uuid,
    pub sheet_date: NaiveDate,
    pub auto_count: u16,
    pub undecided_count: u16,
    pub unknown_count: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub office_id: Uuid,
    pub sheet_date: NaiveDate,
    pub ran_at: DateTime<Utc>,
    pub auto_count: i32,
    pub undecided_count: i32,
    pub unknown_count: i32,
}

impl TxOutput for Run {}

pub mod sql {
    pub const LIST: &str = "SELECT office_id, sheet_date, ran_at, auto_count, undecided_count, unknown_count \
         FROM alc_api.tenko_sheet_office_runs \
         WHERE tenant_id = $1 AND sheet_date >= $2 AND sheet_date <= $3 ORDER BY sheet_date, office_id";
    /// 一度でも実行した営業所の、事業者の名前を付けた名前と、使い始めた日
    pub const OFFICES: &str =
        "SELECT o.id, concat_ws(' ', COALESCE(c.name, o.company_name), o.name), min(r.sheet_date) \
         FROM alc_api.tenko_sheet_office_runs r \
         JOIN alc_api.tenko_offices o ON o.tenant_id = r.tenant_id AND o.id = r.office_id \
         LEFT JOIN alc_api.tenko_companies c ON c.tenant_id = o.tenant_id AND c.id = o.company_id \
         WHERE r.tenant_id = $1 GROUP BY o.id, o.name, o.company_name, c.name ORDER BY 2, 1";
    /// 点呼簿の日付が $2 以上・$3 未満の、印の無い電話の件数 (日ごと)。$4・$5 は読む着信の時刻の範囲 (別の日へ移した分も拾えるよう広く取る)
    pub const UNMARKED: &str = "SELECT d.day, count(*) FROM alc_api.phone_calls c \
         CROSS JOIN LATERAL (SELECT COALESCE(c.sheet_date, (c.started_at AT TIME ZONE 'Asia/Tokyo')::date) AS day) d \
         WHERE c.tenant_id = $1 AND c.started_at >= $4 AND c.started_at < $5 AND d.day >= $2 AND d.day < $3 \
           AND c.deleted_at IS NULL AND NOT c.dev AND cardinality(c.tenko_kinds) = 0 \
         GROUP BY d.day";
    pub const SAVE: &str = "INSERT INTO alc_api.tenko_sheet_office_runs \
         (tenant_id, office_id, sheet_date, ran_at, auto_count, undecided_count, unknown_count) \
         SELECT $1, id, $3, $4, $5, $6, $7 FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2 \
         ON CONFLICT (tenant_id, office_id, sheet_date) DO UPDATE SET ran_at = EXCLUDED.ran_at, \
           auto_count = EXCLUDED.auto_count, undecided_count = EXCLUDED.undecided_count, \
           unknown_count = EXCLUDED.unknown_count";
}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid, range: Range) -> Result<Vec<Run>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::LIST,
                    &[
                        (&tenant_id, Type::UUID),
                        (&range.from, Type::DATE),
                        (&range.to, Type::DATE),
                    ],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|r| Run {
                    office_id: r.get(0),
                    sheet_date: r.get(1),
                    ran_at: r.get(2),
                    auto_count: r.get(3),
                    undecided_count: r.get(4),
                    unknown_count: r.get(5),
                })
                .collect())
        })
    })
    .await
}

/// 点呼簿を使っている営業所
struct Office {
    id: Uuid,
    name: String,
    /// 使い始めた日
    first: NaiveDate,
}

impl TxOutput for Office {}

async fn offices(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Office>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::OFFICES, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Office {
                    id: r.get(0),
                    name: r.get(1),
                    first: r.get(2),
                })
                .collect())
        })
    })
    .await
}

/// その日の、印の無い電話の件数
struct Unmarked {
    day: NaiveDate,
    count: i64,
}

impl TxOutput for Unmarked {}

async fn unmarked(
    pg: &mut PgClient,
    tenant_id: Uuid,
    from: NaiveDate,
    today: NaiveDate,
) -> Result<Vec<Unmarked>, Error> {
    let start = midnight(from - Days::new(1));
    let end = midnight(today + Days::new(1));
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::UNMARKED,
                    &[
                        (&tenant_id, Type::UUID),
                        (&from, Type::DATE),
                        (&today, Type::DATE),
                        (&start, Type::TIMESTAMPTZ),
                        (&end, Type::TIMESTAMPTZ),
                    ],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|r| Unmarked {
                    day: r.get(0),
                    count: r.get(1),
                })
                .collect())
        })
    })
    .await
}

pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    input: RunInput,
    at: DateTime<Utc>,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let [auto, undecided, unknown] =
                [input.auto_count, input.undecided_count, input.unknown_count].map(i32::from);
            tx.execute_typed(
                sql::SAVE,
                &[
                    (&tenant_id, Type::UUID),
                    (&input.office_id, Type::UUID),
                    (&input.sheet_date, Type::DATE),
                    (&at, Type::TIMESTAMPTZ),
                    (&auto, Type::INT4),
                    (&undecided, Type::INT4),
                    (&unknown, Type::INT4),
                ],
            )
            .await
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route("/tenko/sheet-runs", get(list_handler).put(save_handler))
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    range: Result<Query<Range>, QueryRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Query(range) = range.map_err(|_| bad("invalid_query"))?;
    let got = list(&mut *state.pg.lock().await, tenant_id, range).await;
    Ok(match got {
        Ok(runs) => Json(json!({ "runs": runs })).into_response(),
        Err(e) => state.db_fail("sheet run list", &e).into_response(),
    })
}

async fn save_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<RunInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    if dev.get() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let got = save(&mut *state.pg.lock().await, tenant_id, input, now(&state)).await;
    Ok(written(&state, "sheet run save", got))
}

/// 見る一番古い日: 3 日前。土日祝なら、休みの前の平日まで伸ばす (5 日まで)。alc-app の `TenkoSheetView` の `backlogStart` と同じ
fn oldest_day(today: NaiveDate) -> NaiveDate {
    let back = |n| today - Days::new(n);
    (3..5).map(back).find(|d| is_weekday(*d)).unwrap_or(back(5))
}

/// その日が終わった後に実行したか
fn is_done(run: &Run) -> bool {
    run.ran_at >= midnight(run.sheet_date + Days::new(1))
}

/// 知らせの本文。知らせる事が無ければ None
fn text_of(
    oldest: NaiveDate,
    today: NaiveDate,
    offices: &[Office],
    runs: &[Run],
    unmarked: &[Unmarked],
) -> Option<String> {
    let days = |from: NaiveDate| from.iter_days().take_while(move |day| *day < today);
    let section = |name: &str, lines: Vec<String>| {
        (!lines.is_empty()).then(|| format!("■ {name}\n{}", lines.join("\n")))
    };
    let of_office = |o: &Office| {
        let line = |day: NaiveDate| {
            let label = day.format("%m/%d");
            let run = runs
                .iter()
                .find(|r| r.office_id == o.id && r.sheet_date == day && is_done(r));
            match run {
                Some(r) => (r.undecided_count > 0)
                    .then(|| format!("{label} 要確認 {} 件", r.undecided_count)),
                None => Some(format!("{label} まだ振り分けていません")),
            }
        };
        section(
            &o.name,
            days(oldest.max(o.first)).filter_map(line).collect(),
        )
    };
    let unknown = |day: NaiveDate| {
        let done = runs.iter().filter(|r| r.sheet_date == day && is_done(r));
        let last = done.max_by_key(|r| r.ran_at)?;
        (last.unknown_count > 0)
            .then(|| format!("{} 要確認 {} 件", day.format("%m/%d"), last.unknown_count))
    };
    // どの営業所もまだ使い始めていない日
    let no_record = |day: NaiveDate| {
        let left = unmarked.iter().find(|u| u.day == day)?;
        offices.iter().all(|o| day < o.first).then(|| {
            let label = day.format("%m/%d");
            format!(
                "{label} まだ振り分けていません (印の無い電話 {} 件)",
                left.count
            )
        })
    };
    let mut sections: Vec<String> = section(
        "振り分けの記録がありません",
        days(oldest).filter_map(no_record).collect(),
    )
    .into_iter()
    .collect();
    sections.extend(offices.iter().filter_map(of_office));
    sections.extend(section(
        "車両の分からない電話",
        days(oldest).filter_map(unknown).collect(),
    ));
    (!sections.is_empty()).then(|| {
        format!(
            "【点呼簿の振り分け】\n{}\n運行管理者の画面の「点呼簿 (Excel)」を開いて、振り分けてください",
            sections.join("\n")
        )
    })
}

/// 13 時の知らせ (Cron から毎日)。返すのは、1 人以上に届いたテナントの数。1 つのテナントで失敗しても次へ進む
pub async fn run(state: &AppState) -> usize {
    let today = in_jst(now(state)).date_naive();
    if today.weekday() == Weekday::Sun || holidays(today.year()).contains(&today) {
        return 0;
    }
    let list = tenants(&mut *state.pg.lock().await).await;
    let list = list.unwrap_or_else(|e| {
        state.db_fail("sheet run tenants", &e);
        Vec::new()
    });
    let mut sent = 0;
    for Tenant(tenant_id) in list {
        match send(state, tenant_id, today).await {
            Ok(done) => sent += usize::from(done),
            Err(e) => {
                state.db_fail("sheet run notice", &e);
            }
        }
    }
    sent
}

/// 送る間は DB の lock も transaction も持たない
async fn send(state: &AppState, tenant_id: Uuid, today: NaiveDate) -> Result<bool, Error> {
    let offices = offices(&mut *state.pg.lock().await, tenant_id).await?;
    let from = oldest_day(today);
    let range = Range { from, to: today };
    let runs = list(&mut *state.pg.lock().await, tenant_id, range).await?;
    let unmarked = unmarked(&mut *state.pg.lock().await, tenant_id, from, today).await?;
    let Some(text) = text_of(from, today, &offices, &runs, &unmarked) else {
        return Ok(false);
    };
    let mut to = notice_recipients(&mut *state.pg.lock().await, tenant_id, NOTICE_GROUP).await?;
    // 宛先をまだ選んでいない間も黙らない
    if to.is_empty() {
        let group = phone_calls::NOTICE_GROUP;
        to = notice_recipients(&mut *state.pg.lock().await, tenant_id, group).await?;
    }
    Ok(send_to_all(state, tenant_id, to, &text).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_back_three_days_or_to_the_weekday_before_the_days_off() {
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        for (today, want) in [
            ((12, 24), (12, 21)), // 木 → 月
            ((12, 23), (12, 18)), // 水 → 日・土 → 金
            ((12, 22), (12, 18)), // 火 → 土 → 金
            ((12, 21), (12, 18)), // 月 → 金
            ((9, 24), (9, 19)),   // 5 連休の後は 5 日前まで
        ] {
            assert_eq!(oldest_day(day(today.0, today.1)), day(want.0, want.1));
        }
    }
}
