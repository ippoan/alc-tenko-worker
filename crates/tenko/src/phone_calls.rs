//! 携帯への電話の着信履歴 (alc-migrations 275 の `phone_calls`・`phone_call_phones`)。rust-alc-api には無い口。
//!
//! 点呼受付の PC に ESP32 (ippoan/hfp-webrtc-bridge) でつないだ携帯への着信を、画面 (alc-app) が自動で残す。
//! ESP32 をつないでいない電話の分は、画面から手で足す。**どの口も運行管理者席の鍵と admin だけ** (ほかは 403)。
//!
//! - `GET /tenko/phone-calls?from=&to=&limit=` — 鳴り始めの新しい順。`{"calls": [{"id", "source", "phone_mac",
//!   "caller_number", "caller_name", "memo", "started_at", "answered_at", "ended_at", "dev"}],
//!   "phones": [{"phone_mac", "name"}]}`。`from` 以上・`to` 未満 (RFC 3339)、`limit` は既定 200・上限 1000
//! - `PUT /tenko/phone-calls/{id}` — 自動の行。id は画面が着信ごとに決め、鳴り始め・番号が分かった・出た・終わったのたびに
//!   同じ id で送る。本文 `{"phone_mac", "started_at", "caller_number"?, "answered_at"?, "ended_at"?}`。
//!   後から分かった値だけを足し、**一度入った値と、人が書いた名前・メモは変えない** (送り直し・順番の前後で壊れない)
//! - `POST /tenko/phone-calls` — 手入力 (201)。本文 `{"started_at", "phone_mac"?, "caller_number"?, "caller_name"?, "memo"?,
//!   "answered_at"?, "ended_at"?}`
//! - `PATCH /tenko/phone-calls/{id}` — 書き直し。本文は POST と同じ形で全部の欄。**自動の行は名前とメモだけ**を書き換える
//! - `DELETE /tenko/phone-calls/{id}` — 1 件を消す (204)。番号・名前・メモは DB からも値ごと消し、「どの携帯にいつ」だけを
//!   印付きで残す (携帯の履歴を読み直しても戻らないように)
//! - `POST /tenko/phone-calls/history` — 携帯の中の着信履歴 (ESP32 の HISTORY) で、記録の無い着信だけを足す
//!   (`{"added": 件数}`)。本文 `{"phone_mac", "calls": [{"started_at", "caller_number"?, "answered"}]}` (200 件まで。
//!   超えたら `invalid_limit`)。同じ携帯で鳴り始めが前後 60 秒以内の行 (消したものも含む) が在れば記録済みとみなす。
//!   通話の長さは携帯から取れないので、出た着信は `ended_at` が無い
//! - `PUT /tenko/phone-call-phones/{mac}` — 携帯の名前 `{"name"}`。空なら消す (204)
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_query`・`invalid_limit`・`invalid_phone`・`invalid_number`・
//! `invalid_text` (名前 100 文字・メモ 2000 文字まで)・`invalid_time` (鳴り始め ≦ 出た ≦ 終わり)。
//!
//! dev端末 (`X-Device-Dev: 1`) の行は `dev = true` で残す。この表は dev の軸 (RLS) を持たない。
//! 電話番号・名前・メモは個人情報なので、ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{AuthUser, DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::filing::{error as status_error, is_admin};
use crate::AppState;

/// 一覧の既定の件数
pub const DEFAULT_LIMIT: i64 = 200;
/// 一覧の件数の上限
pub const MAX_LIMIT: i64 = 1000;

#[derive(Debug, Default, Deserialize)]
pub struct CallFilter {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
}

/// 着信 1 件の本文 (PUT・POST・PATCH で共通)
#[derive(Debug, Clone, Deserialize)]
pub struct CallInput {
    pub started_at: DateTime<Utc>,
    pub phone_mac: Option<String>,
    pub caller_number: Option<String>,
    pub caller_name: Option<String>,
    pub memo: Option<String>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// 携帯の中の履歴 1 件
#[derive(Debug, Deserialize)]
pub struct HistoryCall {
    pub started_at: DateTime<Utc>,
    pub caller_number: Option<String>,
    pub answered: bool,
}

#[derive(Debug, Deserialize)]
pub struct HistoryInput {
    pub phone_mac: String,
    pub calls: Vec<HistoryCall>,
}

/// 一度に受ける携帯の履歴の件数 (ESP32 は着信・不在を 50 件ずつ送る)
pub const MAX_HISTORY: usize = 200;

#[derive(Debug, Deserialize)]
pub struct PhoneInput {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    pub id: Uuid,
    pub source: String,
    pub phone_mac: Option<String>,
    pub caller_number: Option<String>,
    pub caller_name: Option<String>,
    pub memo: Option<String>,
    pub started_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub dev: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Phone {
    pub phone_mac: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallList {
    pub calls: Vec<Call>,
    pub phones: Vec<Phone>,
}

impl TxOutput for CallList {}

/// MAC アドレスの形 (小文字・コロン区切り。275 の CHECK と同じ)
pub fn valid_mac(s: &str) -> bool {
    s.len() == 17
        && s.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                matches!(b, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

/// 電話番号の形 (275 の CHECK と同じ)
pub fn valid_number(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'*' | b'#' | b'-'))
}

/// 前後の空白を除き、空なら None にする
fn tidy(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// 本文を整えて検める
pub fn check(input: CallInput) -> Result<CallInput, &'static str> {
    let c = CallInput {
        phone_mac: tidy(input.phone_mac),
        caller_number: tidy(input.caller_number),
        caller_name: tidy(input.caller_name),
        memo: tidy(input.memo),
        ..input
    };
    if c.phone_mac.as_deref().is_some_and(|m| !valid_mac(m)) {
        return Err("invalid_phone");
    }
    if c.caller_number.as_deref().is_some_and(|n| !valid_number(n)) {
        return Err("invalid_number");
    }
    let too_long = |v: &Option<String>, max: usize| {
        v.as_deref()
            .is_some_and(|s| s.chars().count() > max || s.contains('\0'))
    };
    if too_long(&c.caller_name, 100) || too_long(&c.memo, 2000) {
        return Err("invalid_text");
    }
    let after_start = |t: Option<DateTime<Utc>>| t.is_none_or(|t| t >= c.started_at);
    let order = match (c.answered_at, c.ended_at) {
        (Some(a), Some(e)) => e >= a,
        _ => true,
    };
    if !(after_start(c.answered_at) && after_start(c.ended_at) && order) {
        return Err("invalid_time");
    }
    Ok(c)
}

pub mod sql {
    pub const LIST: &str = "SELECT id, source, phone_mac, caller_number, caller_name, memo, \
         started_at, answered_at, ended_at, dev FROM alc_api.phone_calls \
         WHERE tenant_id = $1 AND deleted_at IS NULL \
           AND ($2::timestamptz IS NULL OR started_at >= $2) \
           AND ($3::timestamptz IS NULL OR started_at < $3) \
         ORDER BY started_at DESC, id DESC LIMIT $4";
    pub const PHONES: &str = "SELECT phone_mac, name FROM alc_api.phone_call_phones \
         WHERE tenant_id = $1 ORDER BY name, phone_mac";
    /// 自動の行: 無ければ足し、在れば空いている欄だけを埋める。時刻の前後が合わない値は入れない
    pub const UPSERT_AUTO: &str = "INSERT INTO alc_api.phone_calls AS c \
         (id, tenant_id, source, phone_mac, caller_number, started_at, answered_at, ended_at, dev) \
         VALUES ($2, $1, 'auto', $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (id) DO UPDATE SET \
           caller_number = COALESCE(c.caller_number, EXCLUDED.caller_number), \
           answered_at = COALESCE(c.answered_at, \
             CASE WHEN EXCLUDED.answered_at >= c.started_at \
               AND (c.ended_at IS NULL OR EXCLUDED.answered_at <= c.ended_at) THEN EXCLUDED.answered_at END), \
           ended_at = COALESCE(c.ended_at, GREATEST(EXCLUDED.ended_at, \
             CASE WHEN EXCLUDED.ended_at IS NOT NULL THEN GREATEST(c.started_at, c.answered_at) END)), \
           updated_at = now() \
         WHERE c.tenant_id = $1 AND c.source = 'auto' AND c.deleted_at IS NULL";
    pub const INSERT_MANUAL: &str = "INSERT INTO alc_api.phone_calls \
         (tenant_id, source, phone_mac, caller_number, caller_name, memo, started_at, answered_at, ended_at, dev) \
         VALUES ($1, 'manual', $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id";
    /// 書き直し。自動の行は名前とメモだけ
    pub const EDIT: &str =
        "UPDATE alc_api.phone_calls SET caller_name = $3, memo = $4, updated_at = now(), \
           phone_mac = CASE source WHEN 'manual' THEN $5 ELSE phone_mac END, \
           caller_number = CASE source WHEN 'manual' THEN $6 ELSE caller_number END, \
           started_at = CASE source WHEN 'manual' THEN $7 ELSE started_at END, \
           answered_at = CASE source WHEN 'manual' THEN $8 ELSE answered_at END, \
           ended_at = CASE source WHEN 'manual' THEN $9 ELSE ended_at END \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    pub const DELETE: &str =
        "UPDATE alc_api.phone_calls SET deleted_at = now(), updated_at = now(), \
           caller_number = NULL, caller_name = NULL, memo = NULL \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    /// 携帯の履歴のうち、記録の無い着信だけを足す
    pub const ADD_HISTORY: &str = "INSERT INTO alc_api.phone_calls \
         (tenant_id, source, phone_mac, caller_number, started_at, answered_at, ended_at, dev) \
         SELECT $1, 'auto', $2, h.number, h.at, CASE WHEN h.answered THEN h.at END, \
           CASE WHEN NOT h.answered THEN h.at END, $6 \
         FROM unnest($3::timestamptz[], $4::text[], $5::bool[]) AS h(at, number, answered) \
         WHERE NOT EXISTS (SELECT 1 FROM alc_api.phone_calls c \
           WHERE c.tenant_id = $1 AND c.phone_mac = $2 \
             AND c.started_at BETWEEN h.at - interval '60 seconds' AND h.at + interval '60 seconds')";
    pub const SET_PHONE: &str =
        "INSERT INTO alc_api.phone_call_phones (tenant_id, phone_mac, name) \
         VALUES ($1, $2, $3) ON CONFLICT (tenant_id, phone_mac) \
         DO UPDATE SET name = EXCLUDED.name, updated_at = now()";
    pub const DELETE_PHONE: &str =
        "DELETE FROM alc_api.phone_call_phones WHERE tenant_id = $1 AND phone_mac = $2";
}

pub async fn list(
    pg: &mut PgClient,
    tenant_id: Uuid,
    filter: CallFilter,
    limit: i64,
) -> Result<CallList, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let calls = tx
                .query_typed(
                    sql::LIST,
                    &[
                        (&tenant_id, Type::UUID),
                        (&filter.from, Type::TIMESTAMPTZ),
                        (&filter.to, Type::TIMESTAMPTZ),
                        (&limit, Type::INT8),
                    ],
                )
                .await?
                .iter()
                .map(|r| Call {
                    id: r.get(0),
                    source: r.get(1),
                    phone_mac: r.get(2),
                    caller_number: r.get(3),
                    caller_name: r.get(4),
                    memo: r.get(5),
                    started_at: r.get(6),
                    answered_at: r.get(7),
                    ended_at: r.get(8),
                    dev: r.get(9),
                })
                .collect();
            let phones = tx
                .query_typed(sql::PHONES, &[(&tenant_id, Type::UUID)])
                .await?
                .iter()
                .map(|r| Phone {
                    phone_mac: r.get(0),
                    name: r.get(1),
                })
                .collect();
            Ok(CallList { calls, phones })
        })
    })
    .await
}

/// 自動の行を足す・埋める。書けた行数 (0 = 別のテナントの id か手入力の行)
pub async fn upsert_auto(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    c: CallInput,
    dev: bool,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::UPSERT_AUTO,
                &[
                    (&tenant_id, Type::UUID),
                    (&id, Type::UUID),
                    (&c.phone_mac, Type::TEXT),
                    (&c.caller_number, Type::TEXT),
                    (&c.started_at, Type::TIMESTAMPTZ),
                    (&c.answered_at, Type::TIMESTAMPTZ),
                    (&c.ended_at, Type::TIMESTAMPTZ),
                    (&dev, Type::BOOL),
                ],
            )
            .await
        })
    })
    .await
}

pub async fn insert_manual(
    pg: &mut PgClient,
    tenant_id: Uuid,
    c: CallInput,
    dev: bool,
) -> Result<Uuid, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            Ok(tx
                .query_typed_one(
                    sql::INSERT_MANUAL,
                    &[
                        (&tenant_id, Type::UUID),
                        (&c.phone_mac, Type::TEXT),
                        (&c.caller_number, Type::TEXT),
                        (&c.caller_name, Type::TEXT),
                        (&c.memo, Type::TEXT),
                        (&c.started_at, Type::TIMESTAMPTZ),
                        (&c.answered_at, Type::TIMESTAMPTZ),
                        (&c.ended_at, Type::TIMESTAMPTZ),
                        (&dev, Type::BOOL),
                    ],
                )
                .await?
                .get(0))
        })
    })
    .await
}

pub async fn edit(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    c: CallInput,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::EDIT,
                &[
                    (&tenant_id, Type::UUID),
                    (&id, Type::UUID),
                    (&c.caller_name, Type::TEXT),
                    (&c.memo, Type::TEXT),
                    (&c.phone_mac, Type::TEXT),
                    (&c.caller_number, Type::TEXT),
                    (&c.started_at, Type::TIMESTAMPTZ),
                    (&c.answered_at, Type::TIMESTAMPTZ),
                    (&c.ended_at, Type::TIMESTAMPTZ),
                ],
            )
            .await
        })
    })
    .await
}

pub async fn delete(pg: &mut PgClient, tenant_id: Uuid, id: Uuid) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(sql::DELETE, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await
        })
    })
    .await
}

/// 携帯の履歴から、記録の無い着信を足す。足した件数
pub async fn add_history(
    pg: &mut PgClient,
    tenant_id: Uuid,
    input: HistoryInput,
    dev: bool,
) -> Result<u64, Error> {
    let at: Vec<_> = input.calls.iter().map(|c| c.started_at).collect();
    let answered: Vec<_> = input.calls.iter().map(|c| c.answered).collect();
    // 番号の形でないもの (携帯が入れてくる「非通知」等の文字) は番号なしとして残す
    let numbers: Vec<_> = input
        .calls
        .into_iter()
        .map(|c| tidy(c.caller_number).filter(|n| valid_number(n)))
        .collect();
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::ADD_HISTORY,
                &[
                    (&tenant_id, Type::UUID),
                    (&input.phone_mac, Type::TEXT),
                    (&at, Type::TIMESTAMPTZ_ARRAY),
                    (&numbers, Type::TEXT_ARRAY),
                    (&answered, Type::BOOL_ARRAY),
                    (&dev, Type::BOOL),
                ],
            )
            .await
        })
    })
    .await
}

/// 携帯の名前を付ける (None なら消す)
pub async fn set_phone(
    pg: &mut PgClient,
    tenant_id: Uuid,
    mac: String,
    name: Option<String>,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let key = [(&tenant_id as _, Type::UUID), (&mac as _, Type::TEXT)];
            match &name {
                Some(name) => {
                    let [t, m] = key;
                    tx.execute_typed(sql::SET_PHONE, &[t, m, (name, Type::TEXT)])
                        .await
                }
                None => tx.execute_typed(sql::DELETE_PHONE, &key).await,
            }
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tenko/phone-calls", get(list_handler).post(create_handler))
        .route(
            "/tenko/phone-calls/{id}",
            put(auto_handler).patch(edit_handler).delete(delete_handler),
        )
        .route("/tenko/phone-calls/history", post(history_handler))
        .route("/tenko/phone-call-phones/{mac}", put(phone_handler))
}

/// 断る理由 (status と固定の語)
struct Reject(StatusCode, &'static str);

impl IntoResponse for Reject {
    fn into_response(self) -> Response {
        status_error(self.0, self.1)
    }
}

fn bad(word: &'static str) -> Reject {
    Reject(StatusCode::BAD_REQUEST, word)
}

/// 運行管理者席の鍵か admin でなければ 403
fn guard(dev: &DeviceDevSlot, user: &Option<Extension<AuthUser>>) -> Result<(), Reject> {
    if dev.is_tenko_manager() || is_admin(user) {
        Ok(())
    } else {
        Err(Reject(StatusCode::FORBIDDEN, "forbidden"))
    }
}

fn body(input: Result<Json<CallInput>, JsonRejection>) -> Result<CallInput, Reject> {
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    check(input).map_err(bad)
}

fn path_id(id: Result<Path<Uuid>, PathRejection>) -> Result<Uuid, Reject> {
    id.map(|Path(id)| id)
        .map_err(|_| Reject(StatusCode::NOT_FOUND, "not_found"))
}

/// 書いた行数の応答 (0 行なら 404)
fn written(state: &AppState, stage: &'static str, got: Result<u64, Error>) -> Response {
    match got {
        Ok(0) => StatusCode::NOT_FOUND.into_response(),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => state.db_fail(stage, &e).into_response(),
    }
}

type User = Option<Extension<AuthUser>>;
type CallBody = Result<Json<CallInput>, JsonRejection>;
type IdPath = Result<Path<Uuid>, PathRejection>;

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    filter: Result<Query<CallFilter>, QueryRejection>,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let Query(filter) = filter.map_err(|_| bad("invalid_query"))?;
    let limit = filter.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(bad("invalid_limit"));
    }
    let mut pg = state.pg.lock().await;
    Ok(match list(&mut pg, tenant_id, filter, limit).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => state.db_fail("phone call list", &e).into_response(),
    })
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: CallBody,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let input = body(input)?;
    let mut pg = state.pg.lock().await;
    Ok(
        match insert_manual(&mut pg, tenant_id, input, dev.get()).await {
            Ok(id) => (StatusCode::CREATED, Json(json!({ "id": id }))).into_response(),
            Err(e) => state.db_fail("phone call create", &e).into_response(),
        },
    )
}

async fn auto_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
    input: CallBody,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let (id, input) = (path_id(id)?, body(input)?);
    if input.phone_mac.is_none() {
        return Err(bad("invalid_phone"));
    }
    let mut pg = state.pg.lock().await;
    let got = upsert_auto(&mut pg, tenant_id, id, input, dev.get()).await;
    Ok(written(&state, "phone call record", got))
}

async fn edit_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
    input: CallBody,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let (id, input) = (path_id(id)?, body(input)?);
    let mut pg = state.pg.lock().await;
    let got = edit(&mut pg, tenant_id, id, input).await;
    Ok(written(&state, "phone call edit", got))
}

async fn delete_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let id = path_id(id)?;
    let mut pg = state.pg.lock().await;
    let got = delete(&mut pg, tenant_id, id).await;
    Ok(written(&state, "phone call delete", got))
}

async fn history_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<HistoryInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    if !valid_mac(&input.phone_mac) {
        return Err(bad("invalid_phone"));
    }
    if input.calls.len() > MAX_HISTORY {
        return Err(bad("invalid_limit"));
    }
    let mut pg = state.pg.lock().await;
    Ok(
        match add_history(&mut pg, tenant_id, input, dev.get()).await {
            Ok(n) => Json(json!({ "added": n })).into_response(),
            Err(e) => state.db_fail("phone call history", &e).into_response(),
        },
    )
}

async fn phone_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    Path(mac): Path<String>,
    input: Result<Json<PhoneInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&dev, &user)?;
    if !valid_mac(&mac) {
        return Err(bad("invalid_phone"));
    }
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let name = tidy(Some(input.name));
    if name
        .as_deref()
        .is_some_and(|n| n.chars().count() > 100 || n.contains('\0'))
    {
        return Err(bad("invalid_text"));
    }
    let mut pg = state.pg.lock().await;
    // 無い名前を消すのも成功とする
    let got = set_phone(&mut pg, tenant_id, mac, name).await;
    Ok(written(&state, "phone name", got.map(|n| n.max(1))))
}
