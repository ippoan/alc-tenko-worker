//! 電話帳: 電話番号に付けた名前 (alc-migrations 278 の `phone_book`)。社員でも LINE WORKS のメンバーでもない相手の名前を、
//! 着信履歴 ([`crate::phone_calls`] の `book_name`) に出す。**どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `GET /tenko/phone-calls/phone-book` — 名前の順。`{"entries": [{"id", "number", "name", "updated_at"}]}`
//! - `POST /tenko/phone-calls/phone-book` — 本文 `{"number", "name"}` → 201 `{"id"}`。同じ番号が在れば名前を書き換えて 200 `{"id"}`
//! - `DELETE /tenko/phone-calls/phone-book/{id}` — 1 件を行ごと消す (204、無ければ 404)。番号を変えるときは消して足す
//!
//! 番号は [`dial!`] の式で揃えて残す。着信の行には写さず、読むときに同じ式で揃えて結び付ける
//! (後から登録しても過去の着信に名前が出る。着信を消しても電話帳は残る)。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_number` (着信の番号の形で、数字を 1 つ以上含む)・
//! `invalid_text` (名前 1〜100 文字)。dev の軸は持たない (dev端末の席の編集も同じ電話帳に入る)。
//! 番号・名前は個人情報なので、ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::phone_calls::{
    bad, guard, path_id, tidy, too_long, valid_number, written, IdPath, Reject, User,
};
use crate::AppState;

/// 電話番号の式 `$x` を揃える SQL の式: ハイフンを除き、先頭の `+810`・`+81` を `0` にする。揃え方はこの 1 つだけ
macro_rules! dial {
    ($x:literal) => {
        concat!(
            "regexp_replace(replace(",
            $x,
            ", '-', ''), '^\\+810?', '0')"
        )
    };
}
pub(crate) use dial;

#[derive(Debug, Deserialize)]
pub struct EntryInput {
    pub number: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub id: Uuid,
    pub number: String,
    pub name: String,
    pub updated_at: DateTime<Utc>,
}

impl TxOutput for Entry {}

pub mod sql {
    pub const LIST: &str = "SELECT id, number, name, updated_at FROM alc_api.phone_book \
         WHERE tenant_id = $1 ORDER BY name, number";
    /// 同じ番号が在れば名前を書き換える。返すのは id と「新しく足したか」
    pub const SAVE: &str = concat!(
        "INSERT INTO alc_api.phone_book AS b (tenant_id, number, name) VALUES ($1, ",
        dial!("$2"),
        ", $3) ON CONFLICT (tenant_id, number) \
         DO UPDATE SET name = EXCLUDED.name, updated_at = now() \
         RETURNING b.id, b.xmax = 0"
    );
    pub const DELETE: &str = "DELETE FROM alc_api.phone_book WHERE tenant_id = $1 AND id = $2";
}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Entry>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Entry {
                    id: r.get(0),
                    number: r.get(1),
                    name: r.get(2),
                    updated_at: r.get(3),
                })
                .collect())
        })
    })
    .await
}

/// 足す・名前を書き換える。id と「新しく足したか」
pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    number: String,
    name: String,
) -> Result<(Uuid, bool), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_one(
                    sql::SAVE,
                    &[
                        (&tenant_id, Type::UUID),
                        (&number, Type::TEXT),
                        (&name, Type::TEXT),
                    ],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
    })
    .await
}

pub async fn remove(pg: &mut PgClient, tenant_id: Uuid, id: Uuid) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(sql::DELETE, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tenko/phone-calls/phone-book",
            get(list_handler).post(save_handler),
        )
        .route("/tenko/phone-calls/phone-book/{id}", delete(delete_handler))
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
        Ok(entries) => Json(json!({ "entries": entries })).into_response(),
        Err(e) => state.db_fail("phone book list", &e).into_response(),
    })
}

async fn save_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<EntryInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let number = tidy(Some(input.number))
        .filter(|n| valid_number(n) && n.bytes().any(|b| b.is_ascii_digit()))
        .ok_or(bad("invalid_number"))?;
    let name = tidy(Some(input.name))
        .filter(|n| !too_long(n, 100))
        .ok_or(bad("invalid_text"))?;
    let got = save(&mut *state.pg.lock().await, tenant_id, number, name).await;
    Ok(match got {
        Ok((id, added)) => {
            let status = if added {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (status, Json(json!({ "id": id }))).into_response()
        }
        Err(e) => state.db_fail("phone book save", &e).into_response(),
    })
}

async fn delete_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let id = path_id(id)?;
    let got = remove(&mut *state.pg.lock().await, tenant_id, id).await;
    Ok(written(&state, "phone book delete", got))
}
