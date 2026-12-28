//! 遠隔点呼の指示事項の登録の履歴 (alc-migrations 301 の `tenko_instruction_history`。Refs ippoan/alc-app#1317)。
//! 登録した文 1 つにつき 1 行。全員に共通の文 ([`crate::settings`]) と乗務員ごとの文 ([`crate::employee_instructions`]) の
//! 登録・変更・削除が、同じ transaction の中でここの関数を呼ぶ。
//!
//! - `GET /tenko/instruction-history` — 動きのあった順 (新しい順) に [`LIMIT`] 件まで。どの口とも同じく運行管理者席の鍵・admin・
//!   ログインした運行管理者だけ ([`crate::phone_calls::guard`])。`{"history": [{"id", "employee_name", "employee_code", "instruction",
//!   "mode", "starts_on", "ends_on", "state", "created_at", "created_by_name", "ended_at", "ended_by_name"}]}`。
//!   共通の文は `employee_name`・`mode` が null
//!
//! `state`: `changed` (変更した) / `deleted` (削除した) / `used` (「1 回だけ」を使った。`ended_at` は使った時刻) / `expired` (期限切れ) /
//! `scheduled` (開始日の前) / `active` (有効)。
//!
//! 操作した人は氏名の写し: 席の鍵なら、その席に登録されている運行管理者。ログインなら、結び付いた社員、無ければログインの表示名。
//! 分からなければ null のまま登録は通す。履歴を取り始める前の登録は、変更・削除したときに 1 行できる。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TenantTx, TxOutput};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::phone_calls::{guard, Reject, User};
use crate::seat_managers::device_id_from_headers;
use crate::AppState;

/// 一覧の件数
pub const LIMIT: i64 = 200;

/// 登録を終えた理由
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ended {
    Changed,
    Deleted,
}

impl Ended {
    fn as_str(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Deleted => "deleted",
        }
    }
}

/// 操作した人を引く手がかり (ログインが在ればログイン、無ければ席の端末 id)
#[derive(Debug, Clone, Default)]
pub struct Actor {
    device_id: Option<String>,
    user_id: Option<Uuid>,
}

impl Actor {
    pub(crate) fn new(user: &User, headers: &HeaderMap) -> Self {
        match user {
            Some(Extension(u)) => Self {
                device_id: None,
                user_id: Some(u.user_id),
            },
            None => Self {
                device_id: device_id_from_headers(headers),
                user_id: None,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub id: Uuid,
    pub employee_name: Option<String>,
    pub employee_code: Option<String>,
    pub instruction: String,
    pub mode: Option<String>,
    pub starts_on: Option<NaiveDate>,
    pub ends_on: Option<NaiveDate>,
    pub state: String,
    pub created_at: Option<DateTime<Utc>>,
    pub created_by_name: Option<String>,
    pub ended_at: Option<DateTime<Utc>>,
    pub ended_by_name: Option<String>,
}

impl TxOutput for Row {}

pub mod sql {
    /// 操作した人の氏名。$1 tenant_id / $2 席の端末 id / $3 ログインの user_id
    pub const ACTOR: &str = "SELECT COALESCE( \
         (SELECT e.name FROM (SELECT c.employee_id FROM alc_api.tenko_seat_manager_changes c \
             WHERE c.tenant_id = $1 AND c.device_id = $2 ORDER BY c.created_at DESC, c.id DESC LIMIT 1) l \
           JOIN alc_api.employees e ON e.tenant_id = $1 AND e.id = l.employee_id), \
         (SELECT e.name FROM alc_api.users u \
           JOIN alc_api.bp_notify_settings s ON s.tenant_id = u.tenant_id AND s.lineworks_user_id = u.lineworks_id \
           JOIN alc_api.employees e ON e.tenant_id = s.tenant_id AND e.id = s.employee_id AND e.deleted_at IS NULL \
           WHERE u.tenant_id = $1 AND u.id = $3 LIMIT 1), \
         (SELECT u.name FROM alc_api.users u WHERE u.tenant_id = $1 AND u.id = $3))";

    /// 乗務員ごとの登録を足した後に。$1 tenant_id / $2 登録の id / $3 操作した人
    pub const OPEN_ENTRY: &str = "INSERT INTO alc_api.tenko_instruction_history \
             (tenant_id, entry_id, employee_id, instruction, mode, starts_on, ends_on, created_at, created_by_name) \
         SELECT i.tenant_id, i.id, i.employee_id, i.instruction, i.mode, i.starts_on, i.ends_on, i.created_at, $3 \
         FROM alc_api.tenko_employee_instructions i WHERE i.tenant_id = $1 AND i.id = $2";

    /// 乗務員ごとの登録を消す前に (使い終わったものは書かない)。履歴を取り始める前の登録なら行ごと作る。
    /// $1 tenant_id / $2 登録の id / $3 操作した人 / $4 理由
    pub const CLOSE_ENTRY: &str = "INSERT INTO alc_api.tenko_instruction_history \
             (tenant_id, entry_id, employee_id, instruction, mode, starts_on, ends_on, created_at, \
              ended_at, ended_reason, ended_by_name) \
         SELECT i.tenant_id, i.id, i.employee_id, i.instruction, i.mode, i.starts_on, i.ends_on, i.created_at, \
             NOW(), $4, $3 \
         FROM alc_api.tenko_employee_instructions i WHERE i.tenant_id = $1 AND i.id = $2 AND i.used_at IS NULL \
         ON CONFLICT (tenant_id, entry_id) DO UPDATE \
         SET ended_at = EXCLUDED.ended_at, ended_reason = EXCLUDED.ended_reason, ended_by_name = EXCLUDED.ended_by_name";

    /// 今の共通の文 (設定の行を lock する)。$1 tenant_id
    pub const COMMON: &str =
        "SELECT NULLIF(btrim(remote_instruction), '') FROM alc_api.tenko_settings \
         WHERE tenant_id = $1 FOR UPDATE";
    /// 共通の文を終える。履歴を取り始める前の登録なら行ごと作る (登録した時刻は分からない)。
    /// $1 tenant_id / $2 前の文 / $3 操作した人 / $4 理由
    pub const CLOSE_COMMON: &str = "WITH c AS (UPDATE alc_api.tenko_instruction_history \
             SET ended_at = NOW(), ended_reason = $4, ended_by_name = $3 \
             WHERE tenant_id = $1 AND entry_id IS NULL AND ended_at IS NULL RETURNING 1) \
         INSERT INTO alc_api.tenko_instruction_history (tenant_id, instruction, ended_at, ended_reason, ended_by_name) \
         SELECT $1, $2, NOW(), $4, $3 WHERE NOT EXISTS (SELECT 1 FROM c)";
    /// $1 tenant_id / $2 新しい文 / $3 操作した人
    pub const OPEN_COMMON: &str = "INSERT INTO alc_api.tenko_instruction_history \
             (tenant_id, instruction, created_at, created_by_name) VALUES ($1, $2, NOW(), $3)";

    /// $1 tenant_id / $2 件数
    pub const LIST: &str = "SELECT h.id, e.name, e.code, h.instruction, h.mode, h.starts_on, h.ends_on, \
             CASE WHEN h.ended_reason IS NOT NULL THEN h.ended_reason \
                 WHEN i.used_at IS NOT NULL THEN 'used' \
                 WHEN h.ends_on < t.today THEN 'expired' \
                 WHEN h.starts_on > t.today THEN 'scheduled' \
                 ELSE 'active' END, \
             h.created_at, h.created_by_name, COALESCE(h.ended_at, i.used_at), h.ended_by_name \
         FROM alc_api.tenko_instruction_history h \
         CROSS JOIN (SELECT (NOW() AT TIME ZONE 'Asia/Tokyo')::date AS today) t \
         LEFT JOIN alc_api.employees e ON e.tenant_id = h.tenant_id AND e.id = h.employee_id \
         LEFT JOIN alc_api.tenko_employee_instructions i ON i.tenant_id = h.tenant_id AND i.id = h.entry_id \
         WHERE h.tenant_id = $1 \
         ORDER BY COALESCE(h.ended_at, i.used_at, h.created_at) DESC, h.created_at DESC NULLS LAST, h.id LIMIT $2";
}

/// 操作した人の氏名 (分からなければ None)
pub async fn actor_name(
    tx: &TenantTx<'_>,
    tenant_id: Uuid,
    actor: &Actor,
) -> Result<Option<String>, Error> {
    Ok(tx
        .query_typed_one(
            sql::ACTOR,
            &[
                (&tenant_id, Type::UUID),
                (&actor.device_id, Type::TEXT),
                (&actor.user_id, Type::UUID),
            ],
        )
        .await?
        .get(0))
}

/// 乗務員ごとの登録を足したことを残す
pub async fn open_entry(
    tx: &TenantTx<'_>,
    tenant_id: Uuid,
    id: Uuid,
    by: &Option<String>,
) -> Result<(), Error> {
    tx.execute_typed(
        sql::OPEN_ENTRY,
        &[
            (&tenant_id, Type::UUID),
            (&id, Type::UUID),
            (by, Type::TEXT),
        ],
    )
    .await
    .map(|_| ())
}

/// 乗務員ごとの登録を変更・削除することを残す (**登録の行を消す前に**呼ぶ)
pub async fn close_entry(
    tx: &TenantTx<'_>,
    tenant_id: Uuid,
    id: Uuid,
    by: &Option<String>,
    why: Ended,
) -> Result<(), Error> {
    tx.execute_typed(
        sql::CLOSE_ENTRY,
        &[
            (&tenant_id, Type::UUID),
            (&id, Type::UUID),
            (by, Type::TEXT),
            (&why.as_str(), Type::TEXT),
        ],
    )
    .await
    .map(|_| ())
}

/// 共通の文を `new` (空白を除いた文。空なら未登録へ) に変えることを残す (**設定を書く前に**呼ぶ)。変わらなければ何もしない
pub async fn change_common(
    tx: &TenantTx<'_>,
    tenant_id: Uuid,
    new: &str,
    actor: &Actor,
) -> Result<(), Error> {
    let old: Option<String> = tx
        .query_typed_opt(sql::COMMON, &[(&tenant_id, Type::UUID)])
        .await?
        .and_then(|r| r.get(0));
    let new = Some(new.trim()).filter(|s| !s.is_empty());
    if old.as_deref() == new {
        return Ok(());
    }
    let by = actor_name(tx, tenant_id, actor).await?;
    if let Some(old) = old {
        let why = if new.is_some() {
            Ended::Changed
        } else {
            Ended::Deleted
        };
        tx.execute_typed(
            sql::CLOSE_COMMON,
            &[
                (&tenant_id, Type::UUID),
                (&old, Type::TEXT),
                (&by, Type::TEXT),
                (&why.as_str(), Type::TEXT),
            ],
        )
        .await?;
    }
    if let Some(new) = new {
        tx.execute_typed(
            sql::OPEN_COMMON,
            &[
                (&tenant_id, Type::UUID),
                (&new, Type::TEXT),
                (&by, Type::TEXT),
            ],
        )
        .await?;
    }
    Ok(())
}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Row>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST, &[(&tenant_id, Type::UUID), (&LIMIT, Type::INT8)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Row {
                    id: r.get(0),
                    employee_name: r.get(1),
                    employee_code: r.get(2),
                    instruction: r.get(3),
                    mode: r.get(4),
                    starts_on: r.get(5),
                    ends_on: r.get(6),
                    state: r.get(7),
                    created_at: r.get(8),
                    created_by_name: r.get(9),
                    ended_at: r.get(10),
                    ended_by_name: r.get(11),
                })
                .collect())
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route("/tenko/instruction-history", get(list_handler))
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let got = list(&mut *state.pg.lock().await, tenant_id).await;
    Ok(match got {
        Ok(v) => Json(json!({ "history": v })).into_response(),
        Err(e) => state.db_fail("instruction history", &e).into_response(),
    })
}
