//! 点呼のダッシュボード (rust の `alc_tenko::tenko_sessions` の `dashboard` と repo の写し)。
//!
//! - `GET /tenko/dashboard` — 未消費の予定の数・進行中と中断中 (「中断で終了」も子の点呼で続けてもいない) のセッションの数・今日の完了と
//!   取消と「中断で終了」(`interrupt_closed_at`、migration 262) の数と、超過した予定 (古い順)
//!
//! 「今日」は DB の `CURRENT_DATE` (rust と同じ)。超過の規則は予定超過の通知と同じ ([`crate::overdue::sql::IS_OVERDUE`]):
//! 予定の時刻 + テナントの分数 (`tenko_settings.overdue_minutes`、行が無ければ 60) を過ぎても点呼が完了していない予定
//! (未消費、または消費したセッションが completed・cancelled 以外で「中断で終了」もしていない。中断で終了した点呼は
//! 終わっているので超過に入らない。rust は未消費だけを定数 60 分で見ていた)。予定超過を通知しない予定
//! (`overdue_notify` が false。migration 266) も超過の一覧に入らない。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use const_format::concatcp;
use serde::Serialize;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::models::{schedule, TenkoSchedule, SCHEDULE_COLUMNS};
use crate::overdue::sql::IS_OVERDUE;
use crate::{set_device_dev, AppState};

/// rust の `TenkoDashboard`
#[derive(Debug, PartialEq, Serialize)]
pub struct Dashboard {
    pub pending_schedules: i64,
    pub active_sessions: i64,
    pub interrupted_sessions: i64,
    pub completed_today: i64,
    pub cancelled_today: i64,
    /// 今日「中断で終了」した中断 (rust に無い。Refs ippoan/alc-app#676)
    pub interrupt_closed_today: i64,
    pub overdue_schedules: Vec<TenkoSchedule>,
}

impl TxOutput for Dashboard {}

pub mod sql {
    use super::*;

    /// 6 つの件数を 1 文で (中断中は「中断で終了」していなく、`parent_session_id` でこの行を指す子 (子の点呼で続けた親) も
    /// いないものだけ。再開済みでキオスクの続き待ちは中断中に数える)。$1 tenant_id
    pub const COUNTS: &str = "SELECT \
         (SELECT COUNT(*) FROM alc_api.tenko_schedules WHERE tenant_id = $1 AND consumed = FALSE), \
         (SELECT COUNT(*) FROM alc_api.tenko_sessions WHERE tenant_id = $1 AND status NOT IN ('completed', 'cancelled', 'interrupted')), \
         (SELECT COUNT(*) FROM alc_api.tenko_sessions p WHERE p.tenant_id = $1 AND p.status = 'interrupted' AND p.interrupt_closed_at IS NULL \
           AND NOT EXISTS (SELECT 1 FROM alc_api.tenko_sessions c WHERE c.tenant_id = p.tenant_id AND c.parent_session_id = p.id)), \
         (SELECT COUNT(*) FROM alc_api.tenko_sessions WHERE tenant_id = $1 AND status = 'completed' AND completed_at >= CURRENT_DATE), \
         (SELECT COUNT(*) FROM alc_api.tenko_sessions WHERE tenant_id = $1 AND status = 'cancelled' AND completed_at >= CURRENT_DATE), \
         (SELECT COUNT(*) FROM alc_api.tenko_sessions WHERE tenant_id = $1 AND status = 'interrupted' AND interrupt_closed_at >= CURRENT_DATE)";

    /// 超過した予定 (古い順。規則は [`IS_OVERDUE`] = 通知と同じ)。$1 tenant_id。列は `SCHEDULE_COLUMNS` を `s.` つきで
    pub const OVERDUE: &str = concatcp!(
        "SELECT ",
        SCHEDULE_COLUMNS,
        " FROM alc_api.tenko_schedules s WHERE s.tenant_id = $1 AND ",
        IS_OVERDUE,
        " ORDER BY s.scheduled_at ASC"
    );
}

pub async fn dashboard(pg: &mut PgClient, tenant_id: Uuid, dev: bool) -> Result<Dashboard, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let c = tx
                .query_typed_one(sql::COUNTS, &[(&tenant_id, Type::UUID)])
                .await?;
            let rows = tx
                .query_typed(sql::OVERDUE, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(Dashboard {
                pending_schedules: c.get(0),
                active_sessions: c.get(1),
                interrupted_sessions: c.get(2),
                completed_today: c.get(3),
                cancelled_today: c.get(4),
                interrupt_closed_today: c.get(5),
                overdue_schedules: rows.iter().map(schedule).collect(),
            })
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route("/tenko/dashboard", get(handler))
}

async fn handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
) -> Result<Json<Dashboard>, StatusCode> {
    let mut pg = state.pg.lock().await;
    dashboard(&mut pg, tenant_id, dev.get())
        .await
        .map(Json)
        .map_err(|e| state.db_fail("dashboard", &e))
}
