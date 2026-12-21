//! 運行管理者の勤務割 (alc-migrations 288 の `manager_shifts`・`manager_duty_roster`)。点呼の営業所 (`tenko_offices`) ごとに
//! シフト (名前・始まり・終わり。終わりが始まり以下なら翌日まで) を決め、日 × シフトに運行管理者 1 人を入れる。alc-app の点呼簿 (Excel) の
//! 点呼者に入れる (Refs ippoan/alc-app#1196)。
//! **どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`]。席の PC で編集する)。
//!
//! - `GET /tenko/manager-shifts` — `{"offices": [{"id", "name", "company_name"}], "shifts": [シフト]}`。営業所は全部を名称の順
//!   (`GET /tenko/offices` は admin だけなので、営業所を選べるように最小の欄だけ返す)。シフトは消したものを除く全営業所ぶんを
//!   (営業所, `sort_order`, 始まり) の順。シフト 1 件 = `{"id", "office_id", "name", "start", "end", "sort_order"}` (時刻は `"HH:MM"`)
//! - `POST /tenko/manager-shifts` — 本文 `{"office_id", "name", "start", "end", "sort_order"?}` → 201 でシフト 1 件 (`sort_order` の既定は 0)
//! - `PUT /tenko/manager-shifts/{id}` — 同じ本文 → 200 でシフト 1 件。営業所は変えない (本文の `office_id` は見ない)。
//!   `sort_order` を送らなければ今のまま。無い・消したシフトは 404
//! - `DELETE /tenko/manager-shifts/{id}` — 204 (論理削除 = `deleted_at`。入っている勤務割は残す)。無い・消したシフトは 404
//! - `GET /tenko/manager-roster?office_id=&from=YYYY-MM-DD&to=YYYY-MM-DD` (from ≦ to、62 日まで) —
//!   `{"shifts": [シフト + "deleted"], "entries": [{"date", "shift_id", "employee_id", "name", "short_name"}]}`。シフトはその営業所の今のものと、
//!   期間の勤務割が指す消したもの。`name` は社員の氏名、`short_name` は運行管理者の略称 (無ければ null)。entries は (日, シフトの順) の順
//! - `PUT /tenko/manager-roster` — 本文 `{"office_id", "dates": ["YYYY-MM-DD", …] (1〜62 件), "entries": [{"shift_id", "employee_id" | null}] (1〜20 件)}`
//!   → 204。日 × 組を 1 つの transaction で入れる (`employee_id` が null の組は消す)。「前の日を写す」「まとめて入れる」は画面がこの口で行う
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_text` (シフトの名前 1〜20 文字)・`invalid_time` (`HH:MM` でない)・
//! `invalid_office` (同じテナントの営業所でない)・`invalid_shift` (その営業所の今のシフトでない。同じシフトが 2 つ)・
//! `invalid_employee` (在籍の運行管理者でない。[`crate::manager_short_names`] と同じ条件)・`invalid_date`・`too_many` (件数・日数の上限)。
//! dev の軸は持たない (略称と同じ)。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use chrono::{NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::{Error, Row};
use uuid::Uuid;

use crate::phone_calls::{bad, guard, path_id, tidy, too_long, IdPath, Reject, User};
use crate::AppState;

/// 勤務割の 1 回で扱える日数 (読む期間・書く日の数)
pub const MAX_DAYS: usize = 62;
/// 勤務割の 1 回で書ける組の数
pub const MAX_ENTRIES: usize = 20;

#[derive(Debug, Deserialize)]
pub struct ShiftInput {
    pub office_id: Option<Uuid>,
    pub name: String,
    pub start: String,
    pub end: String,
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Office {
    pub id: Uuid,
    pub name: String,
    pub company_name: Option<String>,
}

impl TxOutput for Office {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shift {
    pub id: Uuid,
    pub office_id: Uuid,
    pub name: String,
    pub start: String,
    pub end: String,
    pub sort_order: i32,
}

impl TxOutput for Shift {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RosterShift {
    #[serde(flatten)]
    pub shift: Shift,
    pub deleted: bool,
}

impl TxOutput for RosterShift {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub date: NaiveDate,
    pub shift_id: Uuid,
    pub employee_id: Uuid,
    pub name: String,
    pub short_name: Option<String>,
}

impl TxOutput for Entry {}

#[derive(Debug, Deserialize)]
pub struct RosterFilter {
    pub office_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RosterInput {
    pub office_id: Uuid,
    pub dates: Vec<String>,
    pub entries: Vec<EntryInput>,
}

#[derive(Debug, Deserialize)]
pub struct EntryInput {
    pub shift_id: Uuid,
    pub employee_id: Option<Uuid>,
}

/// 書かなかった理由 (400 の語)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Refused(pub &'static str);

impl TxOutput for Refused {}

/// シフトの欄 (`s` の別名で) — id・営業所・名前・始まり・終わり・順
macro_rules! shift_cols {
    () => {
        "s.id, s.office_id, s.name, s.start_time, s.end_time, s.sort_order"
    };
}

pub mod sql {
    pub const OFFICES: &str =
        "SELECT id, name, company_name FROM alc_api.tenko_offices WHERE tenant_id = $1 ORDER BY name, id";
    pub const SHIFTS: &str = concat!(
        "SELECT ",
        shift_cols!(),
        " FROM alc_api.manager_shifts s WHERE s.tenant_id = $1 AND s.deleted_at IS NULL \
         ORDER BY s.office_id, s.sort_order, s.start_time, s.id"
    );
    /// 営業所が同じテナントに無ければ行を返さない
    pub const CREATE: &str = concat!(
        "WITH o AS (SELECT id FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2), \
         s AS (INSERT INTO alc_api.manager_shifts (tenant_id, office_id, name, start_time, end_time, sort_order) \
         SELECT $1, id, $3, $4, $5, COALESCE($6, 0) FROM o \
         RETURNING id, office_id, name, start_time, end_time, sort_order) SELECT ",
        shift_cols!(),
        " FROM s"
    );
    pub const UPDATE: &str = concat!(
        "UPDATE alc_api.manager_shifts s SET name = $3, start_time = $4, end_time = $5, \
         sort_order = COALESCE($6, s.sort_order), updated_at = now() \
         WHERE s.tenant_id = $1 AND s.id = $2 AND s.deleted_at IS NULL RETURNING ",
        shift_cols!()
    );
    pub const DELETE: &str =
        "UPDATE alc_api.manager_shifts SET deleted_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    pub const OFFICE_EXISTS: &str =
        "SELECT EXISTS (SELECT 1 FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2)";
    /// その営業所の今のシフトと、期間 ($3〜$4) の勤務割が指す消したシフト
    pub const ROSTER_SHIFTS: &str = concat!(
        "SELECT ",
        shift_cols!(),
        ", s.deleted_at IS NOT NULL FROM alc_api.manager_shifts s \
         WHERE s.tenant_id = $1 AND s.office_id = $2 AND (s.deleted_at IS NULL OR EXISTS ( \
           SELECT 1 FROM alc_api.manager_duty_roster r \
           WHERE r.tenant_id = $1 AND r.shift_id = s.id AND r.duty_date BETWEEN $3 AND $4)) \
         ORDER BY s.sort_order, s.start_time, s.id"
    );
    pub const ROSTER_ENTRIES: &str = "SELECT r.duty_date, r.shift_id, r.employee_id, e.name, n.short_name \
         FROM alc_api.manager_duty_roster r \
         JOIN alc_api.manager_shifts s ON s.tenant_id = r.tenant_id AND s.id = r.shift_id \
         JOIN alc_api.employees e ON e.tenant_id = r.tenant_id AND e.id = r.employee_id \
         LEFT JOIN alc_api.manager_short_names n ON n.tenant_id = r.tenant_id AND n.employee_id = r.employee_id \
         WHERE r.tenant_id = $1 AND s.office_id = $2 AND r.duty_date BETWEEN $3 AND $4 \
         ORDER BY r.duty_date, s.sort_order, s.start_time, s.id";
    /// $3 のうち、その営業所の今のシフトの数
    pub const CURRENT_SHIFTS: &str = "SELECT count(*) FROM alc_api.manager_shifts \
         WHERE tenant_id = $1 AND office_id = $2 AND deleted_at IS NULL AND id = ANY ($3)";
    /// $2 のうち、在籍の運行管理者の数 ([`crate::manager_short_names`] と同じ条件)
    pub const MANAGERS: &str = concat!(
        "SELECT count(*) FROM alc_api.employees e WHERE e.tenant_id = $1 AND e.id = ANY ($2) AND ",
        crate::manager_short_names::is_manager!()
    );
    pub const CLEAR: &str = "DELETE FROM alc_api.manager_duty_roster \
         WHERE tenant_id = $1 AND shift_id = ANY ($2) AND duty_date = ANY ($3)";
    pub const FILL: &str = "INSERT INTO alc_api.manager_duty_roster (tenant_id, shift_id, duty_date, employee_id) \
         SELECT $1, e.shift_id, d.day, e.employee_id \
         FROM unnest($2::uuid[], $3::uuid[]) AS e (shift_id, employee_id), unnest($4::date[]) AS d (day) \
         ON CONFLICT (tenant_id, shift_id, duty_date) \
         DO UPDATE SET employee_id = EXCLUDED.employee_id, updated_at = now()";
}

/// `HH:MM` (2 桁ずつ) だけを時刻として読む
pub fn parse_time(s: &str) -> Option<NaiveTime> {
    let b = s.as_bytes();
    let shaped =
        b.len() == 5 && b[2] == b':' && [0, 1, 3, 4].iter().all(|&i| b[i].is_ascii_digit());
    shaped
        .then(|| NaiveTime::parse_from_str(s, "%H:%M").ok())
        .flatten()
}

/// `YYYY-MM-DD` だけを日付として読む
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    (s.len() == 10)
        .then(|| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .flatten()
}

fn shift(r: &Row) -> Shift {
    let hm = |t: NaiveTime| t.format("%H:%M").to_string();
    Shift {
        id: r.get(0),
        office_id: r.get(1),
        name: r.get(2),
        start: hm(r.get(3)),
        end: hm(r.get(4)),
        sort_order: r.get(5),
    }
}

/// 検めた後のシフトの欄
#[derive(Debug, Clone)]
pub struct ShiftFields {
    pub name: String,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub sort_order: Option<i32>,
}

pub fn check_shift(input: ShiftInput) -> Result<(Option<Uuid>, ShiftFields), &'static str> {
    let name = tidy(Some(input.name))
        .filter(|n| !too_long(n, 20))
        .ok_or("invalid_text")?;
    let (Some(start), Some(end)) = (parse_time(&input.start), parse_time(&input.end)) else {
        return Err("invalid_time");
    };
    let fields = ShiftFields {
        name,
        start,
        end,
        sort_order: input.sort_order,
    };
    Ok((input.office_id, fields))
}

pub async fn list_shifts(
    pg: &mut PgClient,
    tenant_id: Uuid,
) -> Result<(Vec<Office>, Vec<Shift>), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let t = [(&tenant_id as _, Type::UUID)];
            let offices = tx.query_typed(sql::OFFICES, &t).await?;
            let shifts = tx.query_typed(sql::SHIFTS, &t).await?;
            let offices = offices
                .iter()
                .map(|r| Office {
                    id: r.get(0),
                    name: r.get(1),
                    company_name: r.get(2),
                })
                .collect();
            Ok((offices, shifts.iter().map(shift).collect()))
        })
    })
    .await
}

/// `id` が None なら `office_id` の営業所に作る (営業所が無ければ None)。Some なら書き換える (無い・消したなら None)
pub async fn save_shift(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Option<Uuid>,
    office_id: Option<Uuid>,
    f: ShiftFields,
) -> Result<Option<Shift>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (statement, key) = match id {
                None => (sql::CREATE, office_id),
                Some(id) => (sql::UPDATE, Some(id)),
            };
            let row = tx
                .query_typed_opt(
                    statement,
                    &[
                        (&tenant_id, Type::UUID),
                        (&key, Type::UUID),
                        (&f.name, Type::TEXT),
                        (&f.start, Type::TIME),
                        (&f.end, Type::TIME),
                        (&f.sort_order, Type::INT4),
                    ],
                )
                .await?;
            Ok(row.as_ref().map(shift))
        })
    })
    .await
}

/// 消した (論理削除) なら true
pub async fn delete_shift(pg: &mut PgClient, tenant_id: Uuid, id: Uuid) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let n = tx
                .execute_typed(sql::DELETE, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                .await?;
            Ok(n == 1)
        })
    })
    .await
}

/// 営業所が無ければ None
pub async fn roster(
    pg: &mut PgClient,
    tenant_id: Uuid,
    office_id: Uuid,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Option<(Vec<RosterShift>, Vec<Entry>)>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (t, o) = ((&tenant_id as _, Type::UUID), (&office_id as _, Type::UUID));
            let found = tx
                .query_typed_one(sql::OFFICE_EXISTS, &[t.clone(), o.clone()])
                .await?;
            if !found.get::<_, bool>(0) {
                return Ok(None);
            }
            let span = [t, o, (&from, Type::DATE), (&to, Type::DATE)];
            let shifts = tx.query_typed(sql::ROSTER_SHIFTS, &span).await?;
            let entries = tx.query_typed(sql::ROSTER_ENTRIES, &span).await?;
            let shifts = shifts
                .iter()
                .map(|r| RosterShift {
                    shift: shift(r),
                    deleted: r.get(6),
                })
                .collect();
            let entries = entries
                .iter()
                .map(|r| Entry {
                    date: r.get(0),
                    shift_id: r.get(1),
                    employee_id: r.get(2),
                    name: r.get(3),
                    short_name: r.get(4),
                })
                .collect();
            Ok(Some((shifts, entries)))
        })
    })
    .await
}

/// 検めた後の勤務割の書き込み (日は重ねない、シフトは重ならない)
#[derive(Debug, Clone)]
pub struct RosterWrite {
    pub office_id: Uuid,
    pub dates: Vec<NaiveDate>,
    pub entries: Vec<(Uuid, Option<Uuid>)>,
}

pub fn check_roster(input: RosterInput) -> Result<RosterWrite, &'static str> {
    if input.dates.is_empty() || input.entries.is_empty() {
        return Err("invalid_body");
    }
    if input.dates.len() > MAX_DAYS || input.entries.len() > MAX_ENTRIES {
        return Err("too_many");
    }
    let mut dates = input
        .dates
        .iter()
        .map(|d| parse_date(d))
        .collect::<Option<Vec<_>>>()
        .ok_or("invalid_date")?;
    dates.sort_unstable();
    dates.dedup();
    let entries: Vec<(Uuid, Option<Uuid>)> = input
        .entries
        .iter()
        .map(|e| (e.shift_id, e.employee_id))
        .collect();
    let mut shifts: Vec<Uuid> = entries.iter().map(|e| e.0).collect();
    shifts.sort_unstable();
    shifts.dedup();
    if shifts.len() != entries.len() {
        return Err("invalid_shift");
    }
    Ok(RosterWrite {
        office_id: input.office_id,
        dates,
        entries,
    })
}

/// 書いたら None、書かなかったら理由
pub async fn write_roster(
    pg: &mut PgClient,
    tenant_id: Uuid,
    w: RosterWrite,
) -> Result<Option<Refused>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (t, o) = (
                (&tenant_id as _, Type::UUID),
                (&w.office_id as _, Type::UUID),
            );
            let found = tx
                .query_typed_one(sql::OFFICE_EXISTS, &[t.clone(), o.clone()])
                .await?;
            if !found.get::<_, bool>(0) {
                return Ok(Some(Refused("invalid_office")));
            }
            let shifts: Vec<Uuid> = w.entries.iter().map(|e| e.0).collect();
            let current = tx
                .query_typed_one(
                    sql::CURRENT_SHIFTS,
                    &[t.clone(), o, (&shifts, Type::UUID_ARRAY)],
                )
                .await?;
            if current.get::<_, i64>(0) != shifts.len() as i64 {
                return Ok(Some(Refused("invalid_shift")));
            }
            let mut people: Vec<Uuid> = w.entries.iter().filter_map(|e| e.1).collect();
            people.sort_unstable();
            people.dedup();
            let managers = tx
                .query_typed_one(sql::MANAGERS, &[t.clone(), (&people, Type::UUID_ARRAY)])
                .await?;
            if managers.get::<_, i64>(0) != people.len() as i64 {
                return Ok(Some(Refused("invalid_employee")));
            }
            let (filled, cleared): (Vec<&(Uuid, Option<Uuid>)>, Vec<_>) =
                w.entries.iter().partition(|e| e.1.is_some());
            let cleared: Vec<Uuid> = cleared.iter().map(|e| e.0).collect();
            let fill_shifts: Vec<Uuid> = filled.iter().map(|e| e.0).collect();
            let fill_people: Vec<Uuid> = filled.iter().filter_map(|e| e.1).collect();
            let days = (&w.dates as _, Type::DATE_ARRAY);
            tx.execute_typed(
                sql::CLEAR,
                &[t.clone(), (&cleared, Type::UUID_ARRAY), days.clone()],
            )
            .await?;
            tx.execute_typed(
                sql::FILL,
                &[
                    t,
                    (&fill_shifts, Type::UUID_ARRAY),
                    (&fill_people, Type::UUID_ARRAY),
                    days,
                ],
            )
            .await?;
            Ok(None)
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/tenko/manager-shifts",
            get(list_handler).post(create_handler),
        )
        .route(
            "/tenko/manager-shifts/{id}",
            put(update_handler).delete(delete_handler),
        )
        .route(
            "/tenko/manager-roster",
            get(roster_handler).put(write_handler),
        )
}

type ShiftBody = Result<Json<ShiftInput>, JsonRejection>;

fn shift_body(input: ShiftBody) -> Result<(Option<Uuid>, ShiftFields), Reject> {
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    check_shift(input).map_err(bad)
}

fn not_found() -> Reject {
    Reject(StatusCode::NOT_FOUND, "not_found")
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let got = list_shifts(&mut *state.pg.lock().await, tenant_id).await;
    Ok(match got {
        Ok((offices, shifts)) => {
            Json(json!({ "offices": offices, "shifts": shifts })).into_response()
        }
        Err(e) => state.db_fail("manager shift list", &e).into_response(),
    })
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: ShiftBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let (office_id, fields) = shift_body(input)?;
    let office_id = office_id.ok_or(bad("invalid_office"))?;
    let got = save_shift(
        &mut *state.pg.lock().await,
        tenant_id,
        None,
        Some(office_id),
        fields,
    )
    .await;
    match got {
        Ok(Some(s)) => Ok((StatusCode::CREATED, Json(s)).into_response()),
        Ok(None) => Err(bad("invalid_office")),
        Err(e) => Ok(state.db_fail("manager shift save", &e).into_response()),
    }
}

async fn update_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
    input: ShiftBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let id = path_id(id)?;
    let (_, fields) = shift_body(input)?;
    let got = save_shift(
        &mut *state.pg.lock().await,
        tenant_id,
        Some(id),
        None,
        fields,
    )
    .await;
    match got {
        Ok(Some(s)) => Ok(Json(s).into_response()),
        Ok(None) => Err(not_found()),
        Err(e) => Ok(state.db_fail("manager shift save", &e).into_response()),
    }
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
    let got = delete_shift(&mut *state.pg.lock().await, tenant_id, id).await;
    match got {
        Ok(true) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => Err(not_found()),
        Err(e) => Ok(state.db_fail("manager shift delete", &e).into_response()),
    }
}

/// 期間を検める (from ≦ to、62 日まで)
pub fn check_span(filter: RosterFilter) -> Result<(Uuid, NaiveDate, NaiveDate), &'static str> {
    let office_id = filter
        .office_id
        .and_then(|o| Uuid::parse_str(&o).ok())
        .ok_or("invalid_office")?;
    let day = |d: Option<String>| d.as_deref().and_then(parse_date);
    let (Some(from), Some(to)) = (day(filter.from), day(filter.to)) else {
        return Err("invalid_date");
    };
    if from > to {
        return Err("invalid_date");
    }
    if (to - from).num_days() >= MAX_DAYS as i64 {
        return Err("too_many");
    }
    Ok((office_id, from, to))
}

async fn roster_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    filter: Result<Query<RosterFilter>, QueryRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Query(filter) = filter.map_err(|_| bad("invalid_body"))?;
    let (office_id, from, to) = check_span(filter).map_err(bad)?;
    let got = roster(&mut *state.pg.lock().await, tenant_id, office_id, from, to).await;
    match got {
        Ok(Some((shifts, entries))) => {
            Ok(Json(json!({ "shifts": shifts, "entries": entries })).into_response())
        }
        Ok(None) => Err(bad("invalid_office")),
        Err(e) => Ok(state.db_fail("manager roster list", &e).into_response()),
    }
}

async fn write_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: Result<Json<RosterInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let w = check_roster(input).map_err(bad)?;
    let got = write_roster(&mut *state.pg.lock().await, tenant_id, w).await;
    match got {
        Ok(None) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(Some(Refused(word))) => Err(bad(word)),
        Err(e) => Ok(state.db_fail("manager roster save", &e).into_response()),
    }
}
