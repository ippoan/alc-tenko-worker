//! 営業所の略称 (alc-migrations 279 の `office_short_names`)。着信履歴 ([`crate::phone_calls`] の `employee_office`) に出す。
//! **どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `GET /tenko/office-short-names` — 在籍の社員の部門を、コードの順に。`{"offices": [{"source", "code", "name", "short_name"}]}`。
//!   同じコードに名前が 2 つ在れば、新しく更新された社員のもの (`name` は、どの社員にも名前が無ければ null)
//! - `PUT /tenko/office-short-names` — 本文 `{"source", "code", "short_name"}` → 204。`short_name` が空なら消す
//!
//! 鍵は (source, code) で、点呼の営業所との対応 (231 の `tenko_office_sources`) と同じ。部門の名前が変わっても外れず、
//! 別々の部門に同じ略称を付けてよい。表は `dtako_office` (デジタコの営業所) も持てるが、受けるのは今は [`SOURCE`] だけ。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_source`・`invalid_text` (コード 1〜100 文字・略称 20 文字まで)。
//! dev の軸は持たない (電話帳と同じ)。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::phone_calls::{bad, guard, tidy, too_long, written, Reject, User};
use crate::AppState;

/// 一番星の部門C (社員の `department_code`)
pub const SOURCE: &str = "ichiban_dept";

/// 社員 `e` の部門の略称を `s` として結び付ける SQL。主キーの全部の列で引くので行は増えない
macro_rules! short_name_join {
    () => {
        "LEFT JOIN alc_api.office_short_names s ON s.tenant_id = e.tenant_id \
           AND s.source = 'ichiban_dept' AND s.code = e.department_code"
    };
}
pub(crate) use short_name_join;

#[derive(Debug, Deserialize)]
pub struct OfficeInput {
    pub source: String,
    pub code: String,
    pub short_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Office {
    pub source: &'static str,
    pub code: String,
    pub name: Option<String>,
    pub short_name: Option<String>,
}

impl TxOutput for Office {}

pub mod sql {
    pub const LIST: &str = concat!(
        "SELECT DISTINCT ON (e.department_code) e.department_code, e.department, s.short_name \
         FROM alc_api.employees e ",
        short_name_join!(),
        " WHERE e.tenant_id = $1 AND e.deleted_at IS NULL AND e.department_code <> '' \
         ORDER BY e.department_code, e.department IS NULL, e.updated_at DESC, e.id"
    );
    pub const SAVE: &str =
        "INSERT INTO alc_api.office_short_names (tenant_id, source, code, short_name) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (tenant_id, source, code) \
         DO UPDATE SET short_name = EXCLUDED.short_name, updated_at = now()";
    pub const DELETE: &str = "DELETE FROM alc_api.office_short_names \
         WHERE tenant_id = $1 AND source = $2 AND code = $3";
}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Office>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Office {
                    source: SOURCE,
                    code: r.get(0),
                    name: r.get(1),
                    short_name: r.get(2),
                })
                .collect())
        })
    })
    .await
}

/// 略称を付ける (None なら消す)
pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    code: String,
    short_name: Option<String>,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let tenant = (&tenant_id as _, Type::UUID);
            let (source, code) = ((&SOURCE as _, Type::TEXT), (&code as _, Type::TEXT));
            match &short_name {
                Some(name) => {
                    tx.execute_typed(sql::SAVE, &[tenant, source, code, (name, Type::TEXT)])
                        .await
                }
                None => tx.execute_typed(sql::DELETE, &[tenant, source, code]).await,
            }
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/tenko/office-short-names",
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
        Ok(offices) => Json(json!({ "offices": offices })).into_response(),
        Err(e) => state.db_fail("office short name list", &e).into_response(),
    })
}

async fn save_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<OfficeInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    if input.source != SOURCE {
        return Err(bad("invalid_source"));
    }
    let code = tidy(Some(input.code))
        .filter(|c| !too_long(c, 100))
        .ok_or(bad("invalid_text"))?;
    let short_name = tidy(Some(input.short_name));
    if short_name.as_deref().is_some_and(|n| too_long(n, 20)) {
        return Err(bad("invalid_text"));
    }
    let got = save(&mut *state.pg.lock().await, tenant_id, code, short_name).await;
    // 無い略称を消すのも成功とする
    Ok(written(
        &state,
        "office short name save",
        got.map(|n| n.max(1)),
    ))
}
