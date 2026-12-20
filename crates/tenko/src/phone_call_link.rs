//! 着信 1 件から、番号の持ち主 (LINE WORKS の人) と社員を結び付ける。rust-alc-api には無い口。
//!
//! - `GET /tenko/phone-calls/{id}/lineworks-owner` — 番号の持ち主 `{"name": "姓 名" | null, "linked": 社員と結び付いているか}`。
//!   着信・番号が無い、持ち主が 1 人に決まらない = 404 `not_found`。**userId・番号・メールは返さない**
//! - `POST /tenko/phone-calls/{id}/link` — 本文 `{"employee_id"}` → 204。持ち主は**サーバーが引き直す** (画面から userId を受けない)
//!
//! **この結び付け (`bp_notify_settings.lineworks_user_id`、alc-migrations 186) は、血圧の結果の宛先と、auth-worker の権限の判定に
//! 使われる。** だから「血圧の通知」の設定の口 (admin だけ) を席の鍵に開けず、ここでだけ、次を全部満たすときに書く:
//!
//! - 席の鍵なら、その席に今の運行管理者が登録されている (403 `no_seat_manager`)。dev端末は 403
//! - 席の鍵なら、社員の role は空か driver だけ (403 `needs_admin`。manager・admin の社員に結び付けて権限を得られないように)
//! - 持ち主も社員も、まだ結び付いていない (409 `lineworks_user_taken`・`employee_linked`)。社員が居ない = 404 `employee_not_found`
//!
//! 削除済みの社員にだけ結び付いている持ち主は「結び付いていない」とみなし、その行の結び付きを外す。
//! 確かめる・書く・記録 (`bp_notify_link_changes`、alc-migrations 282。追記だけ) は 1 つの transaction。
//! 書いた後に着信の社員を引き直す (失敗しても 204。次の履歴の取得で引き直される)。
//! LINE WORKS に聞けなければ 502 `lineworks_unavailable`。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TenantTx, TxOutput};
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::filing::is_admin;
use crate::phone_calls::{ask_owners, bad, logged_link, path_id, IdPath, Owner, Reject, User};
use crate::seat_managers::{self, device_id_from_headers};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct LinkInput {
    pub employee_id: Uuid,
}

pub mod sql {
    pub const NUMBER: &str = "SELECT caller_number FROM alc_api.phone_calls \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    /// 持ち主 ($2) が、在籍の社員と結び付いているか
    pub const OWNER_LINKED: &str = "SELECT EXISTS (SELECT 1 FROM alc_api.bp_notify_settings s \
         JOIN alc_api.employees e ON e.tenant_id = s.tenant_id AND e.id = s.employee_id \
         WHERE s.tenant_id = $1 AND s.lineworks_user_id = $2 AND e.deleted_at IS NULL)";
    /// 社員の行を lock する (確かめてから書くまでに role を変えさせない)。返すのは「role が空か driver だけか」
    pub const LOCK_EMPLOYEE: &str =
        "SELECT role <@ ARRAY['driver']::text[] FROM alc_api.employees \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE";
    /// 社員の設定の行を、無ければ既定で作って lock する (在る行は変えない)。返すのは「まだ結び付いていないか」
    pub const LOCK_SETTING: &str =
        "INSERT INTO alc_api.bp_notify_settings AS s (tenant_id, employee_id) VALUES ($1, $2) \
         ON CONFLICT (tenant_id, employee_id) DO UPDATE SET updated_at = s.updated_at \
         RETURNING s.lineworks_user_id IS NULL";
    /// 削除済みの社員に残った、持ち主 ($2) の結び付きを外す
    pub const FREE_DELETED: &str =
        "UPDATE alc_api.bp_notify_settings s SET lineworks_user_id = NULL, updated_at = now() \
         FROM alc_api.employees e \
         WHERE s.tenant_id = $1 AND s.lineworks_user_id = $2 \
           AND e.tenant_id = s.tenant_id AND e.id = s.employee_id AND e.deleted_at IS NOT NULL";
    /// 結び付ける (受け取りの設定・メールは変えない)
    pub const SET_OWNER: &str = "UPDATE alc_api.bp_notify_settings \
         SET lineworks_user_id = $3, lineworks_name = $4, updated_at = now() \
         WHERE tenant_id = $1 AND employee_id = $2";
    pub const RECORD: &str = "INSERT INTO alc_api.bp_notify_link_changes \
         (tenant_id, employee_id, device_id, seat_manager_id, user_id) VALUES ($1, $2, $3, $4, $5)";
}

/// 呼び手
#[derive(Debug, Clone)]
enum Who {
    /// 運行管理者席の鍵 (席の端末 id)
    Seat(String),
    /// システム管理者のログイン
    Admin(Uuid),
}

const FORBIDDEN: Reject = Reject(StatusCode::FORBIDDEN, "forbidden");
const NO_SEAT_MANAGER: Reject = Reject(StatusCode::FORBIDDEN, "no_seat_manager");
const NOT_FOUND: Reject = Reject(StatusCode::NOT_FOUND, "not_found");
const TAKEN: Reject = Reject(StatusCode::CONFLICT, "lineworks_user_taken");

/// 確かめた結果 (断るなら理由)。transaction の外へ持ち出す
struct Checked<T>(Result<T, Reject>);

impl TxOutput for Checked<String> {}
impl TxOutput for Checked<()> {}

/// 着信の口と同じく席の鍵か admin だけ。dev端末は断る (本番の結び付きを変えない)
fn who(dev: &DeviceDevSlot, user: &User, headers: &HeaderMap) -> Result<Who, Reject> {
    match user {
        _ if dev.get() => Err(FORBIDDEN),
        _ if dev.is_tenko_manager() => device_id_from_headers(headers)
            .map(Who::Seat)
            .ok_or(NO_SEAT_MANAGER),
        Some(Extension(u)) if is_admin(user) => Ok(Who::Admin(u.user_id)),
        _ => Err(FORBIDDEN),
    }
}

/// 席に登録されている運行管理者 (最新の登録の社員が、今も在籍で運行管理者のとき)
async fn seat_manager(
    tx: &TenantTx<'_>,
    tenant_id: Uuid,
    device_id: &str,
) -> Result<Option<Uuid>, Error> {
    let args = [(&tenant_id as _, Type::UUID), (&device_id as _, Type::TEXT)];
    let latest = tx
        .query_typed_opt(seat_managers::sql::LATEST, &args)
        .await?;
    let Some(id) = latest.map(|r| r.get::<_, Uuid>(0)) else {
        return Ok(None);
    };
    let args = [(&tenant_id as _, Type::UUID), (&id as _, Type::UUID)];
    let row = tx
        .query_typed_one(seat_managers::sql::IS_MANAGER, &args)
        .await?;
    Ok(row.get::<_, bool>(0).then_some(id))
}

/// 着信の番号 (席の鍵なら、先に席の運行管理者を確かめる)
async fn number(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    who: Who,
) -> Result<Checked<String>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            if let Who::Seat(device_id) = &who {
                if seat_manager(tx, tenant_id, device_id).await?.is_none() {
                    return Ok(Checked(Err(NO_SEAT_MANAGER)));
                }
            }
            let row = tx
                .query_typed_opt(sql::NUMBER, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await?;
            let number = row.and_then(|r| r.get::<_, Option<String>>(0));
            Ok(Checked(number.ok_or(NOT_FOUND)))
        })
    })
    .await
}

async fn owner_linked(pg: &mut PgClient, tenant_id: Uuid, user_id: String) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let args = [(&tenant_id as _, Type::UUID), (&user_id as _, Type::TEXT)];
            Ok(tx.query_typed_one(sql::OWNER_LINKED, &args).await?.get(0))
        })
    })
    .await
}

/// 確かめて書く。断るときは何も書かない。同時に先を越されたら一意索引の違反 (Err)
async fn link(
    pg: &mut PgClient,
    tenant_id: Uuid,
    employee_id: Uuid,
    owner: Owner,
    who: Who,
) -> Result<Checked<()>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (device_id, manager, user_id) = match who {
                Who::Admin(user_id) => (None, None, Some(user_id)),
                Who::Seat(device_id) => match seat_manager(tx, tenant_id, &device_id).await? {
                    Some(manager) => (Some(device_id), Some(manager), None),
                    None => return Ok(Checked(Err(NO_SEAT_MANAGER))),
                },
            };
            let employee = [
                (&tenant_id as _, Type::UUID),
                (&employee_id as _, Type::UUID),
            ];
            let holder = [
                (&tenant_id as _, Type::UUID),
                (&owner.user_id as _, Type::TEXT),
            ];
            let found = tx.query_typed_opt(sql::LOCK_EMPLOYEE, &employee).await?;
            let Some(driver_only) = found.map(|r| r.get::<_, bool>(0)) else {
                return Ok(Checked(Err(Reject(
                    StatusCode::NOT_FOUND,
                    "employee_not_found",
                ))));
            };
            if manager.is_some() && !driver_only {
                return Ok(Checked(Err(Reject(StatusCode::FORBIDDEN, "needs_admin"))));
            }
            if tx.query_typed_one(sql::OWNER_LINKED, &holder).await?.get(0) {
                return Ok(Checked(Err(TAKEN)));
            }
            let free: bool = tx
                .query_typed_one(sql::LOCK_SETTING, &employee)
                .await?
                .get(0);
            if !free {
                return Ok(Checked(Err(Reject(
                    StatusCode::CONFLICT,
                    "employee_linked",
                ))));
            }
            tx.execute_typed(sql::FREE_DELETED, &holder).await?;
            let [tenant, id] = employee;
            tx.execute_typed(
                sql::SET_OWNER,
                &[
                    tenant,
                    id,
                    (&owner.user_id, Type::TEXT),
                    (&owner.name, Type::TEXT),
                ],
            )
            .await?;
            tx.execute_typed(
                sql::RECORD,
                &[
                    (&tenant_id, Type::UUID),
                    (&employee_id, Type::UUID),
                    (&device_id, Type::TEXT),
                    (&manager, Type::UUID),
                    (&user_id, Type::UUID),
                ],
            )
            .await?;
            Ok(Checked(Ok(())))
        })
    })
    .await
}

fn db_fail(state: &AppState, stage: &str, e: &Error) -> Reject {
    Reject(state.db_fail(stage, e), "internal_error")
}

/// 着信の番号の持ち主。LINE WORKS に聞く間は DB の lock も transaction も持たない
async fn owner(state: &AppState, tenant_id: Uuid, id: Uuid, who: Who) -> Result<Owner, Reject> {
    let got = number(&mut *state.pg.lock().await, tenant_id, id, who).await;
    let number = got.map_err(|e| db_fail(state, "phone call owner", &e))?.0?;
    let owners = ask_owners(state, tenant_id, vec![number.clone()])
        .await
        .map_err(|label| {
            (state.log)(&format!(
                "tenko: phone call owner failed: lineworks ({label})"
            ));
            Reject(StatusCode::BAD_GATEWAY, "lineworks_unavailable")
        })?;
    let mut users = owners.users.into_iter();
    users.find(|o| o.number == number).ok_or(NOT_FOUND)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tenko/phone-calls/{id}/lineworks-owner",
            get(owner_handler),
        )
        .route("/tenko/phone-calls/{id}/link", post(link_handler))
}

async fn owner_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    id: IdPath,
) -> Result<Json<Value>, Reject> {
    let who = who(&dev, &user, &headers)?;
    let owner = owner(&state, tenant_id, path_id(id)?, who).await?;
    let linked = owner_linked(&mut *state.pg.lock().await, tenant_id, owner.user_id)
        .await
        .map_err(|e| db_fail(&state, "phone call owner", &e))?;
    Ok(Json(json!({ "name": owner.name, "linked": linked })))
}

async fn link_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    id: IdPath,
    input: Result<Json<LinkInput>, JsonRejection>,
) -> Result<StatusCode, Reject> {
    let who = who(&dev, &user, &headers)?;
    let id = path_id(id)?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let owner = owner(&state, tenant_id, id, who.clone()).await?;
    let got = link(
        &mut *state.pg.lock().await,
        tenant_id,
        input.employee_id,
        owner,
        who,
    )
    .await;
    match got {
        Err(e) if e.code() == Some(&SqlState::UNIQUE_VIOLATION) => Err(TAKEN),
        Err(e) => Err(db_fail(&state, "phone call link employee", &e)),
        Ok(Checked(Err(reject))) => Err(reject),
        Ok(Checked(Ok(()))) => {
            logged_link(&state, tenant_id, true).await;
            Ok(StatusCode::NO_CONTENT)
        }
    }
}
