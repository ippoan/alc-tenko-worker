//! 検知器の測定に人が付ける「始業・中間・終業」の印と、測定の頃に乗っていた車両 (alc-migrations 280 の
//! `tenko_measurement_marks`)。rust-alc-api には無い口。
//!
//! 画面 (alc-app) が、旧検知機 (`legacy`) と新しい検知器 (`session` = 点呼の記録) の測定を、電話の着信履歴と点呼簿に行として出す。
//! 測定そのものは画面が持ち、ここに残すのは印だけ。**どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `POST /tenko/measurement-marks/lookup` — 本文 `{"from", "to", "rows": [{"employee_code", "measured_at"}]}` (期間は 8 日まで、
//!   rows は 500 件まで)。`{"marks": [{"source", "ref", "employee_code", "employee_name", "measured_at", "tenko_kinds", "tenko_auto", "sheet_date", "sheet_vehicle", "vehicle"}],
//!   "vehicles": [{"at", "vehicle_name"} | null]}`。`marks` は `from` 以上・`to` 未満に測った、印の付いた測定の全部 (時刻の順。旧検知機の PC に
//!   つながらなくても分かる)。`vehicles` は rows と同じ順
//! - `PUT /tenko/measurement-marks` — 1 つの測定の印を置き換える (204。空なら行を消す)。本文 `{"source", "ref", "employee_code",
//!   "measured_at", "tenko_kinds", "tenko_auto"?, "sheet_date"?, "sheet_vehicle"?}`。`sheet_vehicle` は点呼簿で手で選んだ車番 (alc-migrations 294。`""` で外す。印が空でも、これが在れば行を残す)。`tenko_auto` = true は画面が動態から自動で付けた印 (alc-migrations 293) で、**人が付けた印は変えない・消さない** (そのまま 204)。`sheet_date` は点呼簿に載せる日付 (`YYYY-MM-DD`。alc-migrations 284)。
//!   `""` で外す (測った日に戻す)、送らなければ今のまま。返すときは載せる日付が無ければ null
//!
//! `ref` は測定を見分ける鍵: `session` は点呼の id、`legacy` は `<社員番号> <YYYY/MM/DD HH:MM:SS>` (日本時間。記録の文字のまま)。
//! **旧検知機のアルコールの値は受けない・残さない**: 本文の知らない欄は 400、`legacy` の `ref` は社員番号と時刻から作った文字と
//! 同じでなければ 400。
//!
//! 車両は、デジタコの位置の記録のうち、測った日 (日本時間) の、測定に一番近い 1 行 (始業の測定はデジタコが動き出す前なので、着信の
//! 前後 15 分より広く見る)。保存せず、記録の在る 7 日以内だけ。引けなくても印は返す (車両は null)。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_time` (期間)・`invalid_limit`・`invalid_source`・`invalid_ref`・
//! `invalid_text`・`invalid_tenko_kinds`・`invalid_sheet_date`・`invalid_sheet_vehicle`。
//!
//! dev端末 (`X-Device-Dev: 1`) の印は `dev = true` で残し、本番の応答に混ぜない (逆も)。同じ測定に本番の印が在れば、dev端末からは
//! 変えられない (409 `conflict`)。社員番号・名前・車両は個人情報なので、ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::phone_calls::{
    bad, check_sheet_date, check_sheet_vehicle, day_window, guard, in_jst, now, tidy, tidy_kinds,
    too_long,
};
use crate::phone_calls::{Reject, User};
use crate::{set_device_dev, AppState};

/// 一度に引く期間の長さ (日)
pub const MAX_DAYS: i64 = 8;
/// 一度に車両を引く測定の件数
pub const MAX_ROWS: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupInput {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub rows: Vec<Measured>,
}

/// 誰がいつ測ったか
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measured {
    pub employee_code: Option<String>,
    pub measured_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkInput {
    pub source: String,
    #[serde(rename = "ref")]
    pub key: String,
    pub employee_code: Option<String>,
    pub measured_at: DateTime<Utc>,
    pub tenko_kinds: Vec<String>,
    /// 画面が自動で付けた印か (人が付けた印は変えない)
    #[serde(default)]
    pub tenko_auto: bool,
    /// 点呼簿に載せる日付 `YYYY-MM-DD` (None = 今のまま、`""` = 外す)
    #[serde(default)]
    pub sheet_date: Option<String>,
    /// 点呼簿で手で選んだ車番 (None = 今のまま、`""` = 外す)
    #[serde(default)]
    pub sheet_vehicle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mark {
    pub source: String,
    #[serde(rename = "ref")]
    pub key: String,
    pub employee_code: Option<String>,
    pub employee_name: Option<String>,
    pub measured_at: DateTime<Utc>,
    pub tenko_kinds: Vec<String>,
    /// 画面が自動で付けた印か (false = 人が付けた)
    pub tenko_auto: bool,
    /// 点呼簿に載せる日付 (`YYYY-MM-DD`)。None は測った日のまま
    pub sheet_date: Option<String>,
    /// 点呼簿で手で選んだ車番
    pub sheet_vehicle: Option<String>,
    pub vehicle: Option<Vehicle>,
}

impl TxOutput for Mark {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Vehicle {
    /// デジタコの記録の時刻
    pub at: DateTime<Utc>,
    pub vehicle_name: String,
}

/// 何番目の測定の車両か
struct Found(usize, Vehicle);

impl TxOutput for Found {}

pub mod sql {
    use crate::phone_calls::driver_matches;

    /// 印の付いた測定。名前は、点呼の記録なら点呼の社員、無ければ社員番号の社員
    pub const MARKS: &str = "SELECT m.source, m.ref, m.employee_code, e.name, m.measured_at, m.tenko_kinds, m.sheet_date::text, m.tenko_auto, m.sheet_vehicle \
         FROM alc_api.tenko_measurement_marks m \
         LEFT JOIN alc_api.tenko_sessions s ON s.tenant_id = m.tenant_id \
           AND s.id = CASE m.source WHEN 'session' THEN m.ref::uuid END \
         LEFT JOIN alc_api.employees e ON e.tenant_id = m.tenant_id AND e.id = COALESCE(s.employee_id, \
           (SELECT c.id FROM alc_api.employees c WHERE c.tenant_id = m.tenant_id AND c.code = m.employee_code)) \
         WHERE m.tenant_id = $1 AND m.measured_at >= $2 AND m.measured_at < $3 AND m.dev = $4 \
         ORDER BY m.measured_at, m.source, m.ref";
    /// 測定ごとに、範囲 ($3・$4) の中で測った時刻 ($5) に一番近い記録の 1 行。同じ範囲 (= 同じ日) の記録は 1 回だけ読む。
    /// `split_part` の等号は、人の突き合わせをハッシュ結合にするためだけのもの (無いと 1 日 1.5 万行・100 人で 6 倍遅い)
    pub const NEAREST: &str = concat!(
        "WITH w AS (SELECT * FROM unnest($2::text[], $3::text[], $4::text[], $5::timestamptz[]) \
             WITH ORDINALITY AS w(code, t0, t1, at, n)), \
           l AS MATERIALIZED (SELECT d.t0, l.data_date_time, l.driver_name, l.vehicle_name, l.vehicle_cd \
             FROM (SELECT DISTINCT t0, t1 FROM w) d \
             JOIN alc_api.dtakologs l ON l.tenant_id = $1 \
               AND l.data_date_time >= d.t0 AND l.data_date_time <= d.t1) \
         SELECT DISTINCT ON (w.n) w.n, l.data_date_time, l.vehicle_name \
         FROM w JOIN l ON l.t0 = w.t0 AND split_part(l.driver_name, ')', 1) = '(' || w.code AND ",
        driver_matches!(),
        " ORDER BY w.n, abs(extract(epoch FROM l.data_date_time::timestamptz - w.at)), l.vehicle_cd"
    );
    /// dev端末の印 ($7) は、本番の印を上書きしない。自動の印 ($9) は、人が付けた印を変えない (印の無い行 = 車番だけの行には付ける)
    pub const SAVE: &str = "INSERT INTO alc_api.tenko_measurement_marks AS m \
         (tenant_id, source, ref, employee_code, measured_at, tenko_kinds, dev, sheet_date, tenko_auto, sheet_vehicle) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, NULLIF($8::text, '')::date, $9, NULLIF($10::text, '')) ON CONFLICT (tenant_id, source, ref) \
         DO UPDATE SET employee_code = EXCLUDED.employee_code, measured_at = EXCLUDED.measured_at, \
           tenko_kinds = CASE WHEN EXCLUDED.tenko_auto AND NOT m.tenko_auto AND cardinality(m.tenko_kinds) > 0 THEN m.tenko_kinds ELSE EXCLUDED.tenko_kinds END, \
           tenko_auto = EXCLUDED.tenko_auto AND (m.tenko_auto OR cardinality(m.tenko_kinds) = 0), dev = EXCLUDED.dev, updated_at = now(), \
           sheet_date = CASE WHEN $8::text IS NULL THEN m.sheet_date ELSE EXCLUDED.sheet_date END, \
           sheet_vehicle = CASE WHEN $10::text IS NULL THEN m.sheet_vehicle ELSE EXCLUDED.sheet_vehicle END \
         WHERE m.dev OR NOT EXCLUDED.dev";
    /// 印だけを外す (手で選んだ車番の在る行)
    pub const CLEAR: &str = "UPDATE alc_api.tenko_measurement_marks \
         SET tenko_kinds = '{}', tenko_auto = false, updated_at = now() \
         WHERE tenant_id = $1 AND source = $2 AND ref = $3 AND dev = $4 AND (tenko_auto OR NOT $5) \
           AND sheet_vehicle IS NOT NULL";
    /// 行ごと消す。手で選んだ車番の在る行は、それも外す ($6) ときだけ
    pub const DELETE: &str = "DELETE FROM alc_api.tenko_measurement_marks \
         WHERE tenant_id = $1 AND source = $2 AND ref = $3 AND dev = $4 AND (tenko_auto OR NOT $5) \
           AND ($6 OR sheet_vehicle IS NULL)";
}

pub async fn marks(
    pg: &mut PgClient,
    tenant_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    dev: bool,
) -> Result<Vec<Mark>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            // 点呼の記録 (名前を引く) は dev の軸を持つ
            set_device_dev(tx, dev).await?;
            let rows = tx
                .query_typed(
                    sql::MARKS,
                    &[
                        (&tenant_id, Type::UUID),
                        (&from, Type::TIMESTAMPTZ),
                        (&to, Type::TIMESTAMPTZ),
                        (&dev, Type::BOOL),
                    ],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|r| Mark {
                    source: r.get(0),
                    key: r.get(1),
                    employee_code: r.get(2),
                    employee_name: r.get(3),
                    measured_at: r.get(4),
                    tenko_kinds: r.get(5),
                    sheet_date: r.get(6),
                    tenko_auto: r.get(7),
                    sheet_vehicle: r.get(8),
                    vehicle: None,
                })
                .collect())
        })
    })
    .await
}

/// 測定と同じ順の、一番近い記録の車両
pub async fn vehicles(
    pg: &mut PgClient,
    tenant_id: Uuid,
    rows: &[Measured],
    now: DateTime<Utc>,
) -> Result<Vec<Option<Vehicle>>, Error> {
    let mut got = vec![None; rows.len()];
    let (mut index, mut at) = (Vec::new(), Vec::new());
    let (mut codes, mut from, mut to) = (Vec::new(), Vec::new(), Vec::new());
    for (i, r) in rows.iter().enumerate() {
        if let Some(w) = day_window(r.measured_at, r.employee_code.as_deref(), now) {
            index.push(i);
            at.push(r.measured_at);
            codes.push(w.code);
            from.push(w.from);
            to.push(w.to);
        }
    }
    if index.is_empty() {
        return Ok(got);
    }
    let found: Vec<Found> = pg
        .tenant_tx(tenant_id, move |tx| {
            Box::pin(async move {
                let rows = tx
                    .query_typed(
                        sql::NEAREST,
                        &[
                            (&tenant_id, Type::UUID),
                            (&codes, Type::TEXT_ARRAY),
                            (&from, Type::TEXT_ARRAY),
                            (&to, Type::TEXT_ARRAY),
                            (&at, Type::TIMESTAMPTZ_ARRAY),
                        ],
                    )
                    .await?;
                Ok(rows
                    .iter()
                    .filter_map(|r| {
                        let vehicle = Vehicle {
                            at: DateTime::parse_from_rfc3339(r.get(1)).ok()?.to_utc(),
                            vehicle_name: r.get(2),
                        };
                        Some(Found(r.get::<_, i64>(0) as usize - 1, vehicle))
                    })
                    .collect())
            })
        })
        .await?;
    for Found(n, v) in found {
        got[index[n]] = Some(v);
    }
    Ok(got)
}

/// 本文を整えて検める
pub fn check(input: MarkInput) -> Result<MarkInput, &'static str> {
    let employee_code = tidy(input.employee_code);
    if employee_code.as_deref().is_some_and(|c| too_long(c, 50)) {
        return Err("invalid_text");
    }
    let key = match (input.source.as_str(), &employee_code) {
        ("session", _) => Uuid::parse_str(&input.key)
            .map_err(|_| "invalid_ref")?
            .to_string(),
        ("legacy", Some(code)) => {
            let at = in_jst(input.measured_at).format("%Y/%m/%d %H:%M:%S");
            Some(input.key)
                .filter(|k| *k == format!("{code} {at}"))
                .ok_or("invalid_ref")?
        }
        ("legacy", None) => return Err("invalid_ref"),
        _ => return Err("invalid_source"),
    };
    Ok(MarkInput {
        key,
        employee_code,
        tenko_kinds: tidy_kinds(&input.tenko_kinds)?,
        sheet_date: check_sheet_date(input.sheet_date)?,
        sheet_vehicle: check_sheet_vehicle(input.sheet_vehicle)?,
        ..input
    })
}

/// 印を置き換える (空なら消す)。false = 本番の印が在るので、dev端末からは変えない
pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    m: MarkInput,
    dev: bool,
) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let tenant = (&tenant_id as _, Type::UUID);
            let (source, key) = ((&m.source as _, Type::TEXT), (&m.key as _, Type::TEXT));
            let dev = (&dev as _, Type::BOOL);
            let auto = (&m.tenko_auto as _, Type::BOOL);
            // 車番を選ぶなら、印が無くても行を残す
            let picks = m.sheet_vehicle.as_deref().is_some_and(|k| !k.is_empty());
            if m.tenko_kinds.is_empty() && !picks {
                let unpick = m.sheet_vehicle.is_some();
                if !unpick {
                    let row = [
                        tenant.clone(),
                        source.clone(),
                        key.clone(),
                        dev.clone(),
                        auto.clone(),
                    ];
                    tx.execute_typed(sql::CLEAR, &row).await?;
                }
                // 無い印を消すのも成功とする
                tx.execute_typed(
                    sql::DELETE,
                    &[tenant, source, key, dev, auto, (&unpick, Type::BOOL)],
                )
                .await?;
                return Ok(true);
            }
            let n = tx
                .execute_typed(
                    sql::SAVE,
                    &[
                        tenant,
                        source,
                        key,
                        (&m.employee_code, Type::TEXT),
                        (&m.measured_at, Type::TIMESTAMPTZ),
                        (&m.tenko_kinds, Type::TEXT_ARRAY),
                        dev,
                        (&m.sheet_date, Type::TEXT),
                        auto,
                        (&m.sheet_vehicle, Type::TEXT),
                    ],
                )
                .await?;
            Ok(n > 0)
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tenko/measurement-marks", put(save_handler))
        .route("/tenko/measurement-marks/lookup", post(lookup_handler))
}

async fn lookup_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<LookupInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(LookupInput { from, to, rows }) = input.map_err(|_| bad("invalid_body"))?;
    if to < from || to - from > Duration::days(MAX_DAYS) {
        return Err(bad("invalid_time"));
    }
    if rows.len() > MAX_ROWS {
        return Err(bad("invalid_limit"));
    }
    let mut pg = state.pg.lock().await;
    let mut marks = match marks(&mut pg, tenant_id, from, to, dev.get()).await {
        Ok(m) => m,
        Err(e) => return Ok(state.db_fail("measurement mark list", &e).into_response()),
    };
    // 印の付いた測定と、頼まれた測定の車両を 1 回で引く
    let marked = marks.iter().map(|m| Measured {
        employee_code: m.employee_code.clone(),
        measured_at: m.measured_at,
    });
    let all: Vec<_> = marked.chain(rows).collect();
    let mut found = match vehicles(&mut pg, tenant_id, &all, now(&state)).await {
        Ok(v) => v,
        Err(e) => {
            state.db_fail("measurement vehicle", &e);
            vec![None; all.len()]
        }
    };
    let asked = found.split_off(marks.len());
    for (m, v) in marks.iter_mut().zip(found) {
        m.vehicle = v;
    }
    Ok(Json(json!({ "marks": marks, "vehicles": asked })).into_response())
}

async fn save_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<MarkInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let input = check(input).map_err(bad)?;
    let got = save(&mut *state.pg.lock().await, tenant_id, input, dev.get()).await;
    Ok(match got {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => Reject(StatusCode::CONFLICT, "conflict").into_response(),
        Err(e) => state.db_fail("measurement mark save", &e).into_response(),
    })
}
