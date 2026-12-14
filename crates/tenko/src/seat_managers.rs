//! IT点呼の席の運行管理者の交代の記録 (alc-migrations 247 の `tenko_seat_manager_changes`。追記だけの表)。
//! rust-alc-api には無い口。
//!
//! IT点呼の受け画面 (alc-app の `TenkoItAdminView`) は「この席の運行管理者」を社員番号・カード・指静脈・顔認証で登録し、
//! 席 (ブラウザ) に覚えさせる。その登録のたびに 1 行残し、システム管理者が「いつ・どの席 (営業所) で・誰から誰に」
//! 代わったかを見る。
//!
//! - `POST /tenko/seat-manager-changes` — **運行管理者席の鍵だけ** (`X-Device-Role: device-tenko-manager`)。
//!   本文 `{"employee_id", "method"}` (`method` は `code` = 社員番号 / `card` = IC カード・免許証 / `vein` = 指静脈 / `face` = 社員番号 + 顔認証。alc-migrations 257)。
//!   席は auth-worker が付ける `X-Device-Id` (token の sub)。直前の運行管理者はこの席の最新の行から引く。
//!   直前と同じ人なら書かずに 200 `{"changed": false}`、代われば 201 `{"changed": true, "id"}`。
//!   検める欄: 本文 `invalid_body` / 方法 `invalid_method` / 席の id が無い・形が違う `invalid_device` /
//!   同じテナントの在籍で role に manager か admin を含む社員でない `invalid_manager` (どれも 400 `{"error": "<語>"}`)
//! - `GET /tenko/seat-manager-changes?office_id=&device_id=&from=&to=&limit=` — **admin だけ**。新しい順。
//!   `{"changes": [{"id", "device_id", "offices": [{"id", "name"}], "employee": {"id", "name", "code"},
//!   "previous_employee": {..} | null, "method", "dev", "created_at"}]}`。
//!   `offices` は読む時点で席が所属する営業所 (207 `tenko_office_devices`。名称順)。`office_id` はその営業所の席だけに絞る。
//!   `from`・`to` は RFC 3339 (from 以上・to 未満)。`limit` は既定 200・上限 1000 (外れたら 400 `invalid_limit`)。
//!   クエリが読めない `invalid_query`・`device_id` の形 `invalid_device` も 400。
//!
//! dev端末 (`X-Device-Dev: 1`) の席の行は `dev = true` で残す (本番の行と並べて見分ける)。この表は dev の軸 (RLS) を持たない。
//! ログ・エラー応答は固定の語だけ (社員の名前・端末 id を出さない)。

use alc_core_wasm::{AuthUser, DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::filing::{error as status_error, is_admin};
use crate::AppState;

/// 席の id を運ぶ欄 (auth-worker の device-data-proxy が token の sub を入れる。client の値は通らない)
pub const DEVICE_ID_HEADER: &str = "X-Device-Id";
/// 一覧の既定の件数
pub const DEFAULT_LIMIT: i64 = 200;
/// 一覧の件数の上限
pub const MAX_LIMIT: i64 = 1000;
/// 登録のしかた
pub const METHODS: &[&str] = &["code", "card", "vein", "face"];

/// POST の本文
#[derive(Debug, Deserialize)]
pub struct ChangeInput {
    pub employee_id: Uuid,
    pub method: String,
}

/// GET のクエリ
#[derive(Debug, Default, Deserialize)]
pub struct ChangeFilter {
    pub office_id: Option<Uuid>,
    pub device_id: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OfficeRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EmployeeRef {
    pub id: Uuid,
    pub name: String,
    pub code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub id: Uuid,
    pub device_id: String,
    pub offices: Vec<OfficeRef>,
    pub employee: EmployeeRef,
    pub previous_employee: Option<EmployeeRef>,
    pub method: String,
    pub dev: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChangeList {
    pub changes: Vec<Change>,
}

impl TxOutput for ChangeList {}

/// 書いた結果
#[derive(Debug, Clone, PartialEq)]
pub enum Recorded {
    /// 直前と同じ人 (書かない)
    Same,
    /// 書いた行の id
    Changed(Uuid),
    /// 運行管理者にできない社員
    InvalidManager,
}

impl TxOutput for Recorded {}

/// 端末 id の形 (207 の CHECK と同じ: `^[A-Za-z0-9:_-]{1,64}$`)
pub fn valid_device_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
}

/// `X-Device-Id` をちょうど 1 つ・正しい形のときだけ返す
pub fn device_id_from_headers(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(DEVICE_ID_HEADER).iter();
    match (values.next(), values.next()) {
        (Some(v), None) => v
            .to_str()
            .ok()
            .filter(|s| valid_device_id(s))
            .map(str::to_owned),
        _ => None,
    }
}

pub mod sql {
    /// 運行管理者にできる社員か (在籍で role に manager か admin。offices と同じ規則)
    pub const IS_MANAGER: &str = "SELECT EXISTS (SELECT 1 FROM alc_api.employees \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL AND role && ARRAY['manager', 'admin']::text[])";
    /// この席の直前の運行管理者 (最新の行)
    pub const LATEST: &str = "SELECT employee_id FROM alc_api.tenko_seat_manager_changes \
         WHERE tenant_id = $1 AND device_id = $2 ORDER BY created_at DESC, id DESC LIMIT 1";
    pub const INSERT: &str = "INSERT INTO alc_api.tenko_seat_manager_changes \
         (tenant_id, device_id, employee_id, previous_employee_id, method, dev) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id";
    /// 一覧 (新しい順)。営業所は読む時点の所属 (名称順)
    pub const LIST: &str = "SELECT c.id, c.device_id, c.method, c.dev, c.created_at, \
         e.id, e.name, e.code, p.id, p.name, p.code, \
         COALESCE((SELECT array_agg(o.id ORDER BY o.name, o.id) FROM alc_api.tenko_office_devices d \
           JOIN alc_api.tenko_offices o ON o.tenant_id = d.tenant_id AND o.id = d.office_id \
           WHERE d.tenant_id = c.tenant_id AND d.device_id = c.device_id), '{}'::uuid[]), \
         COALESCE((SELECT array_agg(o.name ORDER BY o.name, o.id) FROM alc_api.tenko_office_devices d \
           JOIN alc_api.tenko_offices o ON o.tenant_id = d.tenant_id AND o.id = d.office_id \
           WHERE d.tenant_id = c.tenant_id AND d.device_id = c.device_id), '{}'::text[]) \
         FROM alc_api.tenko_seat_manager_changes c \
         JOIN alc_api.employees e ON e.tenant_id = c.tenant_id AND e.id = c.employee_id \
         LEFT JOIN alc_api.employees p ON p.tenant_id = c.tenant_id AND p.id = c.previous_employee_id \
         WHERE c.tenant_id = $1 \
           AND ($2::uuid IS NULL OR EXISTS (SELECT 1 FROM alc_api.tenko_office_devices d \
                WHERE d.tenant_id = c.tenant_id AND d.device_id = c.device_id AND d.office_id = $2)) \
           AND ($3::text IS NULL OR c.device_id = $3) \
           AND ($4::timestamptz IS NULL OR c.created_at >= $4) \
           AND ($5::timestamptz IS NULL OR c.created_at < $5) \
         ORDER BY c.created_at DESC, c.id DESC LIMIT $6";
}

/// 交代を 1 行書く (直前と同じ人なら書かない)。社員の検査と直前の引きと書き込みは 1 つの transaction
pub async fn record(
    pg: &mut PgClient,
    tenant_id: Uuid,
    device_id: String,
    input: ChangeInput,
    dev: bool,
) -> Result<Recorded, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let ok: bool = tx
                .query_typed_one(
                    sql::IS_MANAGER,
                    &[(&tenant_id, Type::UUID), (&input.employee_id, Type::UUID)],
                )
                .await?
                .get(0);
            if !ok {
                return Ok(Recorded::InvalidManager);
            }
            let previous: Option<Uuid> = tx
                .query_typed_opt(
                    sql::LATEST,
                    &[(&tenant_id, Type::UUID), (&device_id, Type::TEXT)],
                )
                .await?
                .map(|r| r.get(0));
            if previous == Some(input.employee_id) {
                return Ok(Recorded::Same);
            }
            let id: Uuid = tx
                .query_typed_one(
                    sql::INSERT,
                    &[
                        (&tenant_id, Type::UUID),
                        (&device_id, Type::TEXT),
                        (&input.employee_id, Type::UUID),
                        (&previous, Type::UUID),
                        (&input.method, Type::TEXT),
                        (&dev, Type::BOOL),
                    ],
                )
                .await?
                .get(0);
            Ok(Recorded::Changed(id))
        })
    })
    .await
}

fn employee_ref(
    id: Option<Uuid>,
    name: Option<String>,
    code: Option<String>,
) -> Option<EmployeeRef> {
    Some(EmployeeRef {
        id: id?,
        name: name.unwrap_or_default(),
        code,
    })
}

/// 一覧を読む。`limit` は検めたもの
pub async fn list(
    pg: &mut PgClient,
    tenant_id: Uuid,
    filter: ChangeFilter,
    limit: i64,
) -> Result<ChangeList, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::LIST,
                    &[
                        (&tenant_id, Type::UUID),
                        (&filter.office_id, Type::UUID),
                        (&filter.device_id, Type::TEXT),
                        (&filter.from, Type::TIMESTAMPTZ),
                        (&filter.to, Type::TIMESTAMPTZ),
                        (&limit, Type::INT8),
                    ],
                )
                .await?;
            let changes = rows
                .iter()
                .map(|r| {
                    let ids: Vec<Uuid> = r.get(11);
                    let names: Vec<String> = r.get(12);
                    Change {
                        id: r.get(0),
                        device_id: r.get(1),
                        method: r.get(2),
                        dev: r.get(3),
                        created_at: r.get(4),
                        employee: EmployeeRef {
                            id: r.get(5),
                            name: r.get(6),
                            code: r.get(7),
                        },
                        previous_employee: employee_ref(r.get(8), r.get(9), r.get(10)),
                        offices: ids
                            .into_iter()
                            .zip(names)
                            .map(|(id, name)| OfficeRef { id, name })
                            .collect(),
                    }
                })
                .collect();
            Ok(ChangeList { changes })
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/tenko/seat-manager-changes",
        get(list_handler).post(create_handler),
    )
}

fn forbidden() -> Response {
    status_error(StatusCode::FORBIDDEN, "forbidden")
}

fn error(word: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": word }))).into_response()
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !dev.is_tenko_manager() {
        return forbidden();
    }
    let Ok(input) = serde_json::from_slice::<ChangeInput>(&body) else {
        return error("invalid_body");
    };
    if !METHODS.contains(&input.method.as_str()) {
        return error("invalid_method");
    }
    let Some(device_id) = device_id_from_headers(&headers) else {
        return error("invalid_device");
    };
    let mut pg = state.pg.lock().await;
    match record(&mut pg, tenant_id, device_id, input, dev.get()).await {
        Ok(Recorded::Same) => Json(json!({ "changed": false })).into_response(),
        Ok(Recorded::Changed(id)) => (
            StatusCode::CREATED,
            Json(json!({ "changed": true, "id": id })),
        )
            .into_response(),
        Ok(Recorded::InvalidManager) => error("invalid_manager"),
        Err(e) => state.db_fail("seat manager record", &e).into_response(),
    }
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    auth_user: Option<Extension<AuthUser>>,
    filter: Result<Query<ChangeFilter>, QueryRejection>,
) -> Response {
    if !is_admin(&auth_user) {
        return forbidden();
    }
    let Ok(Query(filter)) = filter else {
        return error("invalid_query");
    };
    let limit = filter.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return error("invalid_limit");
    }
    if filter
        .device_id
        .as_deref()
        .is_some_and(|d| !valid_device_id(d))
    {
        return error("invalid_device");
    }
    let mut pg = state.pg.lock().await;
    match list(&mut pg, tenant_id, filter, limit).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => state.db_fail("seat manager list", &e).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(DEVICE_ID_HEADER, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn device_id_is_exactly_one_valid_value() {
        assert_eq!(
            device_id_from_headers(&headers(&["dev-1:a_B"])),
            Some("dev-1:a_B".to_owned())
        );
        assert_eq!(device_id_from_headers(&headers(&[])), None);
        assert_eq!(device_id_from_headers(&headers(&["a", "b"])), None);
        assert_eq!(device_id_from_headers(&headers(&[""])), None);
        assert_eq!(device_id_from_headers(&headers(&["a b"])), None);
        assert_eq!(device_id_from_headers(&headers(&[&"x".repeat(65)])), None);
        assert!(valid_device_id(&"x".repeat(64)));
        let mut h = HeaderMap::new();
        h.append(
            DEVICE_ID_HEADER,
            axum::http::HeaderValue::from_bytes(b"\xff").unwrap(),
        );
        assert_eq!(device_id_from_headers(&h), None);
    }

    #[test]
    fn employee_ref_needs_id() {
        assert_eq!(employee_ref(None, Some("x".into()), None), None);
        let id = Uuid::nil();
        assert_eq!(
            employee_ref(Some(id), None, Some("1".into())),
            Some(EmployeeRef {
                id,
                name: String::new(),
                code: Some("1".into())
            })
        );
    }
}
