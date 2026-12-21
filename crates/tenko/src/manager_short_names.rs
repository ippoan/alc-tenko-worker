//! 運行管理者の略称 (alc-migrations 287 の `manager_short_names`)。alc-app の点呼簿 (Excel) の点呼者に入れる (Refs ippoan/alc-app#1196)。
//! **どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`]。GET も社員の名前を返すので外さない)。
//!
//! - `GET /tenko/manager-short-names` — 在籍の運行管理者を、社員コードの順に。`{"managers": [{"employee_id", "name", "short_name"}]}`
//!   (`short_name` は無ければ null)
//! - `PUT /tenko/manager-short-names` — 本文 `{"employee_id", "short_name"}` → 204。`short_name` が空なら消す
//!
//! 運行管理者 = 在籍 (消されておらず `retire_date` が空) で、役割 (`role`) に `manager` を含む社員 (alc-app が運行管理者として選ばせる条件と同じ)。
//! 鍵は (tenant_id, employee_id) で、社員を消すと略称も消える。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_text` (略称 20 文字まで)・`invalid_employee` (在籍の運行管理者でない。
//! 別のテナント・退職者・manager でない人)。dev の軸は持たない (営業所の略称と同じ)。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::phone_calls::{bad, guard, tidy, too_long, Reject, User};
use crate::AppState;

/// 社員 `e` が在籍の運行管理者であること
macro_rules! is_manager {
    () => {
        "e.deleted_at IS NULL AND e.retire_date IS NULL AND 'manager' = ANY (e.role)"
    };
}
/// 勤務割 ([`crate::manager_roster`]) も同じ条件で検める
pub(crate) use is_manager;

#[derive(Debug, Deserialize)]
pub struct ManagerInput {
    pub employee_id: Uuid,
    pub short_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Manager {
    pub employee_id: Uuid,
    pub name: String,
    pub short_name: Option<String>,
}

impl TxOutput for Manager {}

pub mod sql {
    pub const LIST: &str = concat!(
        "SELECT e.id, e.name, s.short_name FROM alc_api.employees e \
         LEFT JOIN alc_api.manager_short_names s ON s.tenant_id = e.tenant_id AND s.employee_id = e.id \
         WHERE e.tenant_id = $1 AND ",
        is_manager!(),
        " ORDER BY e.code, e.name, e.id"
    );
    /// 返すのは「在籍の運行管理者か」(でなければ書かない)
    pub const SAVE: &str = concat!(
        "WITH m AS (SELECT e.id FROM alc_api.employees e WHERE e.tenant_id = $1 AND e.id = $2 AND ",
        is_manager!(),
        "), w AS (INSERT INTO alc_api.manager_short_names (tenant_id, employee_id, short_name) \
         SELECT $1, id, $3 FROM m ON CONFLICT (tenant_id, employee_id) \
         DO UPDATE SET short_name = EXCLUDED.short_name, updated_at = now()) \
         SELECT EXISTS (SELECT 1 FROM m)"
    );
    pub const DELETE: &str = concat!(
        "WITH m AS (SELECT e.id FROM alc_api.employees e WHERE e.tenant_id = $1 AND e.id = $2 AND ",
        is_manager!(),
        "), w AS (DELETE FROM alc_api.manager_short_names \
         WHERE tenant_id = $1 AND employee_id IN (SELECT id FROM m)) \
         SELECT EXISTS (SELECT 1 FROM m)"
    );
}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Manager>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Manager {
                    employee_id: r.get(0),
                    name: r.get(1),
                    short_name: r.get(2),
                })
                .collect())
        })
    })
    .await
}

/// 略称を付ける (None なら消す)。在籍の運行管理者でなければ何もせず false
pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    employee_id: Uuid,
    short_name: Option<String>,
) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (t, e) = (
                (&tenant_id as _, Type::UUID),
                (&employee_id as _, Type::UUID),
            );
            let row = match &short_name {
                Some(name) => {
                    tx.query_typed_one(sql::SAVE, &[t, e, (name, Type::TEXT)])
                        .await?
                }
                None => tx.query_typed_one(sql::DELETE, &[t, e]).await?,
            };
            Ok(row.get::<_, bool>(0))
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/tenko/manager-short-names",
        get(list_handler).put(save_handler),
    )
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
        Ok(managers) => Json(json!({ "managers": managers })).into_response(),
        Err(e) => state.db_fail("manager short name list", &e).into_response(),
    })
}

async fn save_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<ManagerInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let short_name = tidy(Some(input.short_name));
    if short_name.as_deref().is_some_and(|n| too_long(n, 20)) {
        return Err(bad("invalid_text"));
    }
    let got = save(
        &mut *state.pg.lock().await,
        tenant_id,
        input.employee_id,
        short_name,
    )
    .await;
    // 無い略称を消すのも成功とする
    match got {
        Ok(true) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => Err(bad("invalid_employee")),
        Err(e) => Ok(state.db_fail("manager short name save", &e).into_response()),
    }
}
