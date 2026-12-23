//! 点呼簿 (Excel) の振り分けの、日ごとの最後の実行の記録 (alc-migrations 295 の `tenko_sheet_runs`) と、13 時の知らせ
//! (Refs ippoan/alc-app#1214)。**口は運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `GET /tenko/sheet-runs?from=&to=` — 点呼簿の日付 (`YYYY-MM-DD`) の `from` 以上・`to` 以下。
//!   `{"runs": [{"sheet_date", "ran_at", "auto_count", "undecided_count"}]}` (日付の順)
//! - `PUT /tenko/sheet-runs` — 本文 `{"sheet_date", "auto_count", "undecided_count"}` → 204。その日の行を今の時刻で上書きする。
//!   dev 端末からは残さない (204)
//!
//! **13 時の知らせ** ([`run`]。worker の Cron Trigger [`CRON`]、本番だけ): 過去 3 日 (3 日前が土日祝なら、休みの前の平日まで。
//! 5 日まで。画面の帯と同じ) のうち、まだ振り分けていない日と「要確認」が残っている日を、着信の知らせと同じ人
//! ([`crate::phone_calls::NOTICE_GROUP`]) へ LINE WORKS で 1 通にして送る。日曜と祝日は送らない (土曜は送る)。
//! 「振り分けた」は、その日が終わった後に実行したとき (当日の実行だけでは、その後の電話が残る)。
//! 記録が 1 つも無いテナント (点呼簿を使っていない) には送らず、使い始めた日より前は数えない。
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
use crate::phone_calls::{bad, guard, in_jst, notice_recipients, now, send_to_all, Reject, User};
use crate::phone_digest::{midnight, tenants, Tenant};
use crate::AppState;

/// 04:00 UTC = 13:00 日本時間 (wrangler.toml の `[triggers]`)。worker の `scheduled` はこの式で分ける
pub const CRON: &str = "0 4 * * *";

#[derive(Debug, Deserialize)]
pub struct Range {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Deserialize)]
pub struct RunInput {
    pub sheet_date: NaiveDate,
    pub auto_count: u16,
    pub undecided_count: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub sheet_date: NaiveDate,
    pub ran_at: DateTime<Utc>,
    pub auto_count: i32,
    pub undecided_count: i32,
}

impl TxOutput for Run {}

pub mod sql {
    pub const LIST: &str = "SELECT sheet_date, ran_at, auto_count, undecided_count \
         FROM alc_api.tenko_sheet_runs \
         WHERE tenant_id = $1 AND sheet_date >= $2 AND sheet_date <= $3 ORDER BY sheet_date";
    /// 使い始めた日 (記録が無ければ NULL)
    pub const FIRST: &str =
        "SELECT min(sheet_date) FROM alc_api.tenko_sheet_runs WHERE tenant_id = $1";
    pub const SAVE: &str = "INSERT INTO alc_api.tenko_sheet_runs \
         (tenant_id, sheet_date, ran_at, auto_count, undecided_count) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (tenant_id, sheet_date) DO UPDATE SET ran_at = EXCLUDED.ran_at, \
           auto_count = EXCLUDED.auto_count, undecided_count = EXCLUDED.undecided_count";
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
                    sheet_date: r.get(0),
                    ran_at: r.get(1),
                    auto_count: r.get(2),
                    undecided_count: r.get(3),
                })
                .collect())
        })
    })
    .await
}

struct First(Option<NaiveDate>);

impl TxOutput for First {}

async fn first_run(pg: &mut PgClient, tenant_id: Uuid) -> Result<First, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_one(sql::FIRST, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(First(row.get(0)))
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
            let (auto, undecided) = (
                i32::from(input.auto_count),
                i32::from(input.undecided_count),
            );
            tx.execute_typed(
                sql::SAVE,
                &[
                    (&tenant_id, Type::UUID),
                    (&input.sheet_date, Type::DATE),
                    (&at, Type::TIMESTAMPTZ),
                    (&auto, Type::INT4),
                    (&undecided, Type::INT4),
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
    Ok(match got {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => state.db_fail("sheet run save", &e).into_response(),
    })
}

/// 見る一番古い日: 3 日前。土日祝なら、休みの前の平日まで伸ばす (5 日まで)。alc-app の `TenkoSheetView` の `backlogStart` と同じ
fn oldest_day(today: NaiveDate) -> NaiveDate {
    let back = |n| today - Days::new(n);
    (3..5).map(back).find(|d| is_weekday(*d)).unwrap_or(back(5))
}

/// 知らせの本文。知らせる事が無ければ None
fn text_of(first: NaiveDate, today: NaiveDate, runs: &[Run]) -> Option<String> {
    let lines: Vec<String> = first
        .iter_days()
        .take_while(|day| *day < today)
        .filter_map(|day| {
            let run = runs.iter().find(|r| r.sheet_date == day);
            let label = day.format("%m/%d");
            match run {
                Some(r) if r.ran_at >= midnight(day + Days::new(1)) => (r.undecided_count > 0)
                    .then(|| format!("{label} 要確認 {} 件", r.undecided_count)),
                _ => Some(format!("{label} まだ振り分けていません")),
            }
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "【点呼簿の振り分け】\n{}\n運行管理者の画面の「点呼簿 (Excel)」を開いて、振り分けてください",
            lines.join("\n")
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
    let First(Some(used)) = first_run(&mut *state.pg.lock().await, tenant_id).await? else {
        return Ok(false);
    };
    let from = oldest_day(today).max(used);
    let range = Range { from, to: today };
    let runs = list(&mut *state.pg.lock().await, tenant_id, range).await?;
    let Some(text) = text_of(from, today, &runs) else {
        return Ok(false);
    };
    let to = notice_recipients(&mut *state.pg.lock().await, tenant_id).await?;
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
            assert_eq!(
                oldest_day(day(today.0, today.1)),
                day(want.0, want.1),
                "{today:?}"
            );
        }
    }
}
