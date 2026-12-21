//! 機器故障 (rust の `alc_tenko::equipment_failures`・repo/equipment_failures.rs の写し)。
//!
//! - `POST /tenko/equipment-failures` (201) — 記録 (種類は決まった 8 つだけ。外れたら 400。検出の時刻の既定は今)
//! - `GET /tenko/equipment-failures` (`?failure_type=&resolved=&session_id=&date_from=&date_to=&page=&per_page=`) — 一覧 (検出の新しい順)
//! - `GET /tenko/equipment-failures/csv` — 期間 (`date_from`・`date_to`) だけで絞った全件の CSV (BOM 付き)
//! - `GET /tenko/equipment-failures/{id}` — 1 件。`PUT` — 解決の記録 (解決の時刻は今)。無ければ 404
//! - `GET /tenko/equipment-failures/{id}/history` — 変更前の行の履歴 `[{changed_at, old_row}]` (古い順。migration 204 の
//!   trigger が解決の記録のたびに残す。故障も履歴も削除・履歴の更新はできない)。履歴が無ければ空の配列
//!
//! rust との違い: 絞り込みは文を組み立てず `($n IS NULL OR ...)` の 1 文にした。記録 (POST) の後に `equipment_failure` を
//! 控え ([`crate::deliver::Outbox`]) に積み、worker が応答の後に webhook とグループ「機器故障」へのメールで送る (測定の口から
//! 預かる [`crate::fire`] と同じ控え。dev端末の要求では積まない)。点呼に結び付く故障は同じ transaction でそのセッションの
//! 乗務員・点呼の種類・運行管理者を引いて載せ、結び付かなければ null。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use const_format::concatcp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::deliver::Event;
use crate::mail::EQUIPMENT_FAILURE;
use crate::models::{failure, paging, with_bom, Arg, EquipmentFailure, FAILURE_COLUMNS};
use crate::records::time;
use crate::{set_device_dev, AppState};

/// 記録できる故障の種類 (rust と同じ)
pub const FAILURE_TYPES: [&str; 9] = [
    "face_recognition_error",
    "measurement_recording_failed",
    "kiosk_offline",
    "database_sync_error",
    "webhook_delivery_failed",
    "session_state_error",
    "photo_storage_error",
    "printer_error",
    "manual_report",
];

/// rust の `CreateEquipmentFailure`
#[derive(Debug, Clone, Deserialize)]
pub struct CreateFailure {
    pub failure_type: String,
    pub description: String,
    pub affected_device: Option<String>,
    pub detected_at: Option<DateTime<Utc>>,
    pub detected_by: Option<String>,
    pub session_id: Option<Uuid>,
}

/// rust の `UpdateEquipmentFailure`
#[derive(Debug, Clone, Deserialize)]
pub struct ResolveFailure {
    pub resolution_notes: Option<String>,
}

/// rust の `EquipmentFailureFilter`
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FailureFilter {
    pub failure_type: Option<String>,
    pub resolved: Option<bool>,
    pub session_id: Option<Uuid>,
    pub date_from: Option<DateTime<Utc>>,
    pub date_to: Option<DateTime<Utc>>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

/// 変更前の行 1 件 (`equipment_failure_history`。`old_row` は変更前の `equipment_failures` の行を JSON にしたもの)
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FailureHistory {
    pub changed_at: DateTime<Utc>,
    pub old_row: serde_json::Value,
}

impl TxOutput for FailureHistory {}

/// rust の `EquipmentFailuresResponse`
#[derive(Debug, Serialize)]
pub struct FailuresResponse {
    pub failures: Vec<EquipmentFailure>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub mod sql {
    use super::*;

    /// $1 tenant_id / $2 failure_type / $3 description / $4 affected_device / $5 detected_at (NULL は今) / $6 detected_by / $7 session_id
    pub const INSERT: &str = concatcp!(
        "INSERT INTO alc_api.equipment_failures (tenant_id, failure_type, description, affected_device, detected_at, detected_by, session_id) \
         VALUES ($1, $2, $3, $4, COALESCE($5, NOW()), $6, $7) RETURNING ",
        FAILURE_COLUMNS
    );

    /// 故障に結び付く点呼のセッション。$1 session_id / $2 tenant_id → employee_id, 社員の名前, tenko_type, responsible_manager_name
    pub const SESSION: &str = "SELECT s.employee_id, \
           (SELECT e.name FROM alc_api.employees e WHERE e.id = s.employee_id AND e.tenant_id = s.tenant_id), \
           s.tenko_type, s.responsible_manager_name \
         FROM alc_api.tenko_sessions s WHERE s.id = $1 AND s.tenant_id = $2";

    /// 絞り込み ($1 tenant_id / $2 failure_type / $3 resolved / $4 session_id / $5 date_from / $6 date_to。NULL は絞らない)
    pub const WHERE: &str = "tenant_id = $1 \
         AND ($2::text IS NULL OR failure_type = $2) \
         AND ($3::bool IS NULL OR (resolved_at IS NOT NULL) = $3) \
         AND ($4::uuid IS NULL OR session_id = $4) \
         AND ($5::timestamptz IS NULL OR detected_at >= $5) \
         AND ($6::timestamptz IS NULL OR detected_at <= $6)";

    pub const COUNT: &str = concatcp!(
        "SELECT COUNT(*) FROM alc_api.equipment_failures WHERE ",
        WHERE
    );

    /// 一覧 ($7 件数 / $8 飛ばす件数)
    pub const LIST: &str = concatcp!(
        "SELECT ",
        FAILURE_COLUMNS,
        " FROM alc_api.equipment_failures WHERE ",
        WHERE,
        " ORDER BY detected_at DESC LIMIT $7 OFFSET $8"
    );

    /// CSV (期間だけで絞る全件。rust と同じ)。$1 tenant_id / $2 date_from / $3 date_to
    pub const CSV: &str = concatcp!(
        "SELECT ",
        FAILURE_COLUMNS,
        " FROM alc_api.equipment_failures WHERE tenant_id = $1 \
         AND ($2::timestamptz IS NULL OR detected_at >= $2) \
         AND ($3::timestamptz IS NULL OR detected_at <= $3) \
         ORDER BY detected_at DESC"
    );

    /// $1 id / $2 tenant_id
    pub const GET: &str = concatcp!(
        "SELECT ",
        FAILURE_COLUMNS,
        " FROM alc_api.equipment_failures WHERE id = $1 AND tenant_id = $2"
    );

    /// 変更前の履歴 (古い順)。$1 tenant_id / $2 failure_id
    pub const HISTORY: &str = "SELECT changed_at, old_row FROM alc_api.equipment_failure_history \
         WHERE tenant_id = $1 AND failure_id = $2 ORDER BY changed_at, id";

    /// 解決の記録。$1 id / $2 tenant_id / $3 resolution_notes
    pub const RESOLVE: &str = concatcp!(
        "UPDATE alc_api.equipment_failures SET resolved_at = NOW(), resolution_notes = $3, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 RETURNING ",
        FAILURE_COLUMNS
    );
}

/// 故障に結び付く点呼のセッションの、メール・webhook に載せる値
#[derive(Debug, Clone, PartialEq)]
pub struct FailureSession {
    pub employee_id: Uuid,
    pub employee_name: Option<String>,
    pub tenko_type: String,
    pub responsible_manager_name: Option<String>,
}

impl TxOutput for FailureSession {}

/// `equipment_failure` の本文 (測定の口の点呼の節目と同じ形)。点呼に結び付かなければ session_id などは null
pub fn event_payload(f: &EquipmentFailure, session: Option<&FailureSession>) -> Value {
    json!({
        "event": EQUIPMENT_FAILURE,
        "timestamp": f.created_at,
        "tenant_id": f.tenant_id,
        "data": {
            "session_id": f.session_id,
            "employee_id": session.map(|s| s.employee_id),
            "employee_name": session.and_then(|s| s.employee_name.clone()),
            "tenko_type": session.map(|s| s.tenko_type.clone()),
            "responsible_manager_name": session.and_then(|s| s.responsible_manager_name.clone()),
            "failure_id": f.id,
            "failure_type": f.failure_type,
            "description": f.description,
            "device_name": f.affected_device,
            "detected_at": f.detected_at,
        }
    })
}

/// 記録し、結び付く点呼のセッション (`session_id` が在って引けたとき) も同じ transaction で引く
pub async fn create(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    input: CreateFailure,
) -> Result<(EquipmentFailure, Option<FailureSession>), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let args: [Arg; 7] = [
                (&tenant_id, Type::UUID),
                (&input.failure_type, Type::TEXT),
                (&input.description, Type::TEXT),
                (&input.affected_device, Type::TEXT),
                (&input.detected_at, Type::TIMESTAMPTZ),
                (&input.detected_by, Type::TEXT),
                (&input.session_id, Type::UUID),
            ];
            let row = failure(&tx.query_typed_one(sql::INSERT, &args).await?);
            let session = match row.session_id {
                Some(id) => tx
                    .query_typed_opt(sql::SESSION, &[(&id, Type::UUID), (&tenant_id, Type::UUID)])
                    .await?
                    .map(|r| FailureSession {
                        employee_id: r.get(0),
                        employee_name: r.get(1),
                        tenko_type: r.get(2),
                        responsible_manager_name: r.get(3),
                    }),
                None => None,
            };
            Ok((row, session))
        })
    })
    .await
}

/// 件数と 1 ページぶん
pub async fn list(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    f: FailureFilter,
    limit: i64,
    offset: i64,
) -> Result<(i64, Vec<EquipmentFailure>), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let args: [Arg; 6] = [
                (&tenant_id, Type::UUID),
                (&f.failure_type, Type::TEXT),
                (&f.resolved, Type::BOOL),
                (&f.session_id, Type::UUID),
                (&f.date_from, Type::TIMESTAMPTZ),
                (&f.date_to, Type::TIMESTAMPTZ),
            ];
            let total: i64 = tx.query_typed_one(sql::COUNT, &args).await?.get(0);
            let mut page_args = args.to_vec();
            page_args.push((&limit, Type::INT8));
            page_args.push((&offset, Type::INT8));
            let rows = tx.query_typed(sql::LIST, &page_args).await?;
            Ok((total, rows.iter().map(failure).collect()))
        })
    })
    .await
}

pub async fn list_for_csv(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    f: FailureFilter,
) -> Result<Vec<EquipmentFailure>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let rows = tx
                .query_typed(
                    sql::CSV,
                    &[
                        (&tenant_id, Type::UUID),
                        (&f.date_from, Type::TIMESTAMPTZ),
                        (&f.date_to, Type::TIMESTAMPTZ),
                    ],
                )
                .await?;
            Ok(rows.iter().map(failure).collect())
        })
    })
    .await
}

pub async fn get_one(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    id: Uuid,
) -> Result<Option<EquipmentFailure>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let row = tx
                .query_typed_opt(sql::GET, &[(&id, Type::UUID), (&tenant_id, Type::UUID)])
                .await?;
            Ok(row.as_ref().map(failure))
        })
    })
    .await
}

pub async fn resolve(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    id: Uuid,
    input: ResolveFailure,
) -> Result<Option<EquipmentFailure>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let row = tx
                .query_typed_opt(
                    sql::RESOLVE,
                    &[
                        (&id, Type::UUID),
                        (&tenant_id, Type::UUID),
                        (&input.resolution_notes, Type::TEXT),
                    ],
                )
                .await?;
            Ok(row.as_ref().map(failure))
        })
    })
    .await
}

pub async fn history(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    id: Uuid,
) -> Result<Vec<FailureHistory>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let rows = tx
                .query_typed(sql::HISTORY, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| FailureHistory {
                    changed_at: r.get(0),
                    old_row: r.get(1),
                })
                .collect())
        })
    })
    .await
}

/// CSV の見出し (rust と同じ 9 列)
pub const CSV_HEADER: [&str; 9] = [
    "id",
    "failure_type",
    "description",
    "affected_device",
    "detected_at",
    "detected_by",
    "resolved_at",
    "resolution_notes",
    "session_id",
];

/// 機器故障の CSV (見出し + 行、BOM 付き)。時刻は点呼記録の CSV と同じ日本時間 (+09:00) の RFC 3339。csv の writer はメモリの Vec に書くので失敗しない
pub fn render_csv(failures: &[EquipmentFailure]) -> Vec<u8> {
    let mut wtr = csv::Writer::from_writer(vec![]);
    wtr.write_record(CSV_HEADER).expect("csv to memory");
    for f in failures {
        wtr.write_record([
            f.id.to_string(),
            f.failure_type.clone(),
            f.description.clone(),
            f.affected_device.clone().unwrap_or_default(),
            time(Some(f.detected_at)),
            f.detected_by.clone().unwrap_or_default(),
            time(f.resolved_at),
            f.resolution_notes.clone().unwrap_or_default(),
            f.session_id.map_or(String::new(), |s| s.to_string()),
        ])
        .expect("csv to memory");
    }
    with_bom(wtr.into_inner().expect("csv to memory"))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tenko/equipment-failures",
            post(create_handler).get(list_handler),
        )
        .route("/tenko/equipment-failures/csv", get(csv_handler))
        .route(
            "/tenko/equipment-failures/{id}",
            get(get_handler).put(resolve_handler),
        )
        .route(
            "/tenko/equipment-failures/{id}/history",
            get(history_handler),
        )
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Json(body): Json<CreateFailure>,
) -> Result<(StatusCode, Json<EquipmentFailure>), StatusCode> {
    if !FAILURE_TYPES.contains(&body.failure_type.as_str()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut pg = state.pg.lock().await;
    let (row, session) = create(&mut pg, tenant_id, dev.get(), body)
        .await
        .map_err(|e| state.db_fail("failure create", &e))?;
    // 応答の後に webhook とメールで送る (dev端末の要求では積まない)
    if !dev.get() {
        state.outbox.push(
            tenant_id,
            Event::new(EQUIPMENT_FAILURE, event_payload(&row, session.as_ref())),
        );
    }
    Ok((StatusCode::CREATED, Json(row)))
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Query(filter): Query<FailureFilter>,
) -> Result<Json<FailuresResponse>, StatusCode> {
    let (page, per_page, offset) = paging(filter.page, filter.per_page);
    let mut pg = state.pg.lock().await;
    let (total, failures) = list(&mut pg, tenant_id, dev.get(), filter, per_page, offset)
        .await
        .map_err(|e| state.db_fail("failure list", &e))?;
    Ok(Json(FailuresResponse {
        failures,
        total,
        page,
        per_page,
    }))
}

async fn csv_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Query(filter): Query<FailureFilter>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut pg = state.pg.lock().await;
    let rows = list_for_csv(&mut pg, tenant_id, dev.get(), filter)
        .await
        .map_err(|e| state.db_fail("failure csv", &e))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"equipment_failures.csv\"",
            ),
        ],
        render_csv(&rows),
    ))
}

async fn get_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Path(id): Path<Uuid>,
) -> Result<Json<EquipmentFailure>, StatusCode> {
    let mut pg = state.pg.lock().await;
    get_one(&mut pg, tenant_id, dev.get(), id)
        .await
        .map_err(|e| state.db_fail("failure get", &e))?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn resolve_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Path(id): Path<Uuid>,
    Json(body): Json<ResolveFailure>,
) -> Result<Json<EquipmentFailure>, StatusCode> {
    let mut pg = state.pg.lock().await;
    resolve(&mut pg, tenant_id, dev.get(), id, body)
        .await
        .map_err(|e| state.db_fail("failure resolve", &e))?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn history_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<FailureHistory>>, StatusCode> {
    let mut pg = state.pg.lock().await;
    history(&mut pg, tenant_id, dev.get(), id)
        .await
        .map(Json)
        .map_err(|e| state.db_fail("failure history", &e))
}
