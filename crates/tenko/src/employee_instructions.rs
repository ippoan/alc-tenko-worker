//! 遠隔点呼で始める業務前の点呼の、乗務員ごとの指示事項 (alc-migrations 300 の `tenko_employee_instructions`。Refs ippoan/alc-app#1317)。
//! 点呼受付で登録しておく。全員に共通の文は [`crate::settings`] の `remote_instruction`。点呼に写す・「1 回だけ」を使い終わりにするのは
//! alc-measurements-worker。**どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`])。
//!
//! - `GET /tenko/employee-instructions` — これから出る分だけ (使い終わった「1 回だけ」と、期限を過ぎた「期間」は出さない)。登録の順。
//!   `{"instructions": [{"id", "employee_id", "employee_name", "employee_code", "instruction", "mode", "starts_on", "ends_on"}]}`
//! - `POST /tenko/employee-instructions` — 本文 `{"employee_id", "instruction", "mode", "starts_on", "ends_on"}` → 201 `{"id"}`
//! - `PUT /tenko/employee-instructions/{id}` — 同じ本文で置き換える → 200 `{"id"}`。**id は新しくなる** (前の文を写して始まった点呼が
//!   終わっても、書き換えた後の「1 回だけ」を使い終わりにしないため)。使い終わった・無い登録は 404
//! - `DELETE /tenko/employee-instructions/{id}` → 204。使い終わった・無い登録は 404
//!
//! `mode`: `once` = 次の 1 回 / `period` = `starts_on` から `ends_on` まで (日本時間の日。両端を含む) / `until_deleted` = 消すまで。
//! 日付は `period` だけに付ける (ほかでは送られても捨てる)。
//!
//! 登録・変更・削除は履歴 ([`crate::instruction_history`]) に残す。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_text` (空か 500 文字超)・`invalid_period` (日付が無い・期限が開始日より前)・
//! `invalid_employee` (在籍の社員でない)。dev の軸は持たない (点呼の設定と同じ)。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::filing::error as status_error;
use crate::instruction_history::{actor_name, close_entry, open_entry, Actor, Ended};
use crate::phone_calls::{bad, guard, tidy, too_long, Reject, User};
use crate::AppState;

/// 文の長さの上限 (文字)
pub const MAX_LEN: usize = 500;

/// 出し方 (表の CHECK と同じ 3 値)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Once,
    Period,
    UntilDeleted,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Period => "period",
            Self::UntilDeleted => "until_deleted",
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Input {
    pub employee_id: Uuid,
    pub instruction: String,
    pub mode: Mode,
    #[serde(default)]
    pub starts_on: Option<NaiveDate>,
    #[serde(default)]
    pub ends_on: Option<NaiveDate>,
}

/// 検めた登録
#[derive(Debug, Clone)]
pub struct Entry {
    employee_id: Uuid,
    instruction: String,
    mode: &'static str,
    period: Option<(NaiveDate, NaiveDate)>,
}

impl Input {
    fn check(self) -> Result<Entry, Reject> {
        let instruction = tidy(Some(self.instruction))
            .filter(|s| !too_long(s, MAX_LEN))
            .ok_or_else(|| bad("invalid_text"))?;
        let period = match (self.mode, self.starts_on, self.ends_on) {
            (Mode::Period, Some(from), Some(to)) if from <= to => Some((from, to)),
            (Mode::Period, ..) => return Err(bad("invalid_period")),
            _ => None,
        };
        Ok(Entry {
            employee_id: self.employee_id,
            instruction,
            mode: self.mode.as_str(),
            period,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Instruction {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_name: String,
    pub employee_code: Option<String>,
    pub instruction: String,
    pub mode: String,
    pub starts_on: Option<NaiveDate>,
    pub ends_on: Option<NaiveDate>,
}

impl TxOutput for Instruction {}

pub mod sql {
    pub const LIST: &str =
        "SELECT i.id, i.employee_id, e.name, e.code, i.instruction, i.mode, i.starts_on, i.ends_on \
         FROM alc_api.tenko_employee_instructions i \
         JOIN alc_api.employees e ON e.tenant_id = i.tenant_id AND e.id = i.employee_id \
         WHERE i.tenant_id = $1 AND i.used_at IS NULL AND e.deleted_at IS NULL AND e.retire_date IS NULL \
           AND (i.ends_on IS NULL OR i.ends_on >= (NOW() AT TIME ZONE 'Asia/Tokyo')::date) \
         ORDER BY i.created_at, i.id";

    /// 在籍の社員のときだけ足す (でなければ 0 行)。
    /// $1 tenant_id / $2 employee_id / $3 instruction / $4 mode / $5 starts_on / $6 ends_on
    pub const INSERT: &str = "INSERT INTO alc_api.tenko_employee_instructions \
             (tenant_id, employee_id, instruction, mode, starts_on, ends_on) \
         SELECT e.tenant_id, e.id, $3, $4, $5, $6 FROM alc_api.employees e \
         WHERE e.tenant_id = $1 AND e.id = $2 AND e.deleted_at IS NULL AND e.retire_date IS NULL \
         RETURNING id";

    /// $1 tenant_id / $2 id
    pub const DELETE: &str = "DELETE FROM alc_api.tenko_employee_instructions \
         WHERE tenant_id = $1 AND id = $2 AND used_at IS NULL";
}

/// 保存の結果
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Saved {
    Id(Uuid),
    /// 置き換える登録が無い (使い終わった・消えた)
    Missing,
    /// 在籍の社員でない
    NoEmployee,
}

impl TxOutput for Saved {}

pub async fn list(pg: &mut PgClient, tenant_id: Uuid) -> Result<Vec<Instruction>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(rows
                .iter()
                .map(|r| Instruction {
                    id: r.get(0),
                    employee_id: r.get(1),
                    employee_name: r.get(2),
                    employee_code: r.get(3),
                    instruction: r.get(4),
                    mode: r.get(5),
                    starts_on: r.get(6),
                    ends_on: r.get(7),
                })
                .collect())
        })
    })
    .await
}

/// 登録を足す。`replaces` が在れば、同じ transaction でその登録を消してから足す (id を新しくする)。
/// 足せなければ (在籍の社員でない) 前の登録は残す
pub async fn save(
    pg: &mut PgClient,
    tenant_id: Uuid,
    replaces: Option<Uuid>,
    entry: Entry,
    actor: Actor,
) -> Result<Saved, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (from, to) = entry.period.unzip();
            let added = tx
                .query_typed_opt(
                    sql::INSERT,
                    &[
                        (&tenant_id, Type::UUID),
                        (&entry.employee_id, Type::UUID),
                        (&entry.instruction, Type::TEXT),
                        (&entry.mode, Type::TEXT),
                        (&from, Type::DATE),
                        (&to, Type::DATE),
                    ],
                )
                .await?;
            let Some(row) = added else {
                return Ok(Saved::NoEmployee);
            };
            let id: Uuid = row.get(0);
            let by = actor_name(tx, tenant_id, &actor).await?;
            let Some(old) = replaces else {
                open_entry(tx, tenant_id, id, &by).await?;
                return Ok(Saved::Id(id));
            };
            close_entry(tx, tenant_id, old, &by, Ended::Changed).await?;
            let args = |id| [(&tenant_id as _, Type::UUID), (id as _, Type::UUID)];
            if tx.execute_typed(sql::DELETE, &args(&old)).await? == 0 {
                // 前の登録が無いので、足した分も取り消す
                tx.execute_typed(sql::DELETE, &args(&id)).await?;
                return Ok(Saved::Missing);
            }
            open_entry(tx, tenant_id, id, &by).await?;
            Ok(Saved::Id(id))
        })
    })
    .await
}

/// 消した行が在ったか
pub async fn delete(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    actor: Actor,
) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let by = actor_name(tx, tenant_id, &actor).await?;
            close_entry(tx, tenant_id, id, &by, Ended::Deleted).await?;
            Ok(tx
                .execute_typed(sql::DELETE, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await?
                > 0)
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tenko/employee-instructions",
            get(list_handler).post(create_handler),
        )
        .route(
            "/tenko/employee-instructions/{id}",
            put(update_handler).delete(delete_handler),
        )
}

fn missing() -> Response {
    status_error(StatusCode::NOT_FOUND, "not_found")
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
        Ok(v) => Json(json!({ "instructions": v })).into_response(),
        Err(e) => state
            .db_fail("employee instruction list", &e)
            .into_response(),
    })
}

async fn save_response(
    state: &AppState,
    tenant_id: Uuid,
    replaces: Option<Uuid>,
    input: Result<Json<Input>, JsonRejection>,
    actor: Actor,
) -> Result<Response, Reject> {
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let entry = input.check()?;
    let got = save(
        &mut *state.pg.lock().await,
        tenant_id,
        replaces,
        entry,
        actor,
    )
    .await;
    let ok = if replaces.is_some() {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    match got {
        Ok(Saved::Id(id)) => Ok((ok, Json(json!({ "id": id }))).into_response()),
        Ok(Saved::Missing) => Ok(missing()),
        Ok(Saved::NoEmployee) => Err(bad("invalid_employee")),
        Err(e) => Ok(state
            .db_fail("employee instruction save", &e)
            .into_response()),
    }
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    save_response(&state, tenant_id, None, input, Actor::new(&user, &headers)).await
}

async fn update_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    save_response(
        &state,
        tenant_id,
        Some(id),
        input,
        Actor::new(&user, &headers),
    )
    .await
}

async fn delete_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let got = delete(
        &mut *state.pg.lock().await,
        tenant_id,
        id,
        Actor::new(&user, &headers),
    )
    .await;
    Ok(match got {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => missing(),
        Err(e) => state
            .db_fail("employee instruction delete", &e)
            .into_response(),
    })
}
