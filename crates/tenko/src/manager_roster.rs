//! 運行管理者の勤務割 (alc-migrations 288 の `manager_shifts`・`manager_duty_roster`)。点呼の営業所 (`tenko_offices`) ごとに
//! シフト (名前・始まり・終わり。終わりが始まり以下なら翌日まで) を決め、日 × シフトに運行管理者 1 人を入れる。alc-app の点呼簿 (Excel) の
//! 点呼者に入れる (Refs ippoan/alc-app#1196)。
//! **どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`crate::phone_calls::guard`]。席の PC で編集する)。
//!
//! シフトは営業所ごとの**グループ** (alc-migrations 290 の `manager_shift_groups`。「平日 = A〜D」「土日 = E・F」など) に入れられる
//! (`group_id`。null = グループなし)。日 (複数) にグループを割り当ててから人を入れる 2 段で、日のグループは
//! `manager_duty_days` (alc-migrations 291。1 営業所 1 日 1 グループ) に覚える。**行の無い日 = グループ未定** で、勤務割の行からの
//! 推定はしない。グループなしのシフトは、グループ未定の日にだけ入れられる。日のグループの割り当ても `PUT /tenko/manager-roster`
//! (`group_id` を付けて `entries` を 0 件で送る)。グループを消しても日の行は消したグループを指して残る (画面が「(削除済み)」と出す)。
//!
//! - `GET /tenko/manager-shifts` — `{"offices": [{"id", "name", "company_name"}], "groups": [グループ], "shifts": [シフト]}`。営業所は全部を
//!   (名称, 事業者名, id) の順 (`GET /tenko/offices` は admin だけなので、営業所を選べるように最小の欄だけ返す)。
//!   `company_name` は営業所に結び付けた事業者 (`tenko_offices.company_id` → `tenko_companies.name`) の名前で、事業者が無ければ
//!   営業所の旧 `company_name` (互換のために残した欄。どちらも無ければ null)。グループは消したものを除く全営業所ぶんを
//!   (営業所, `sort_order`, 名前) の順。グループ 1 件 = `{"id", "office_id", "name", "sort_order"}`。シフトは消したものを除く全営業所ぶんを
//!   (営業所, `sort_order`, 始まり) の順。シフト 1 件 = `{"id", "office_id", "group_id", "name", "start", "end", "sort_order"}` (時刻は `"HH:MM"`)
//! - `POST /tenko/manager-shift-groups` — 本文 `{"office_id", "name", "sort_order"?}` → 201 でグループ 1 件 (`sort_order` の既定は 0)
//! - `PUT /tenko/manager-shift-groups/{id}` — 本文 `{"name", "sort_order"?}` → 200 でグループ 1 件。営業所は変えない。
//!   `sort_order` を送らなければ今のまま。無い・消したグループは 404
//! - `DELETE /tenko/manager-shift-groups/{id}` — 204 (論理削除。**そのグループの今のシフトも同じ transaction で論理削除**。
//!   入っている勤務割は残す)。無い・消したグループは 404
//! - `POST /tenko/manager-shifts` — 本文 `{"office_id", "group_id"?, "name", "start", "end", "sort_order"?}` → 201 でシフト 1 件
//!   (`sort_order` の既定は 0、`group_id` の既定は null = グループなし)
//! - `PUT /tenko/manager-shifts/{id}` — 同じ本文 → 200 でシフト 1 件。営業所は変えない (本文の `office_id` は見ない)。
//!   `group_id` は送った値 (送らなければ null) に替える。`sort_order` を送らなければ今のまま。無い・消したシフトは 404
//! - `DELETE /tenko/manager-shifts/{id}` — 204 (論理削除 = `deleted_at`。入っている勤務割は残す)。無い・消したシフトは 404
//! - `GET /tenko/manager-roster?office_id=&from=YYYY-MM-DD&to=YYYY-MM-DD` (from ≦ to、62 日まで) —
//!   `{"groups": [グループ + "deleted"], "shifts": [シフト + "deleted"], "days": [{"date", "group_id"}], "entries": [{"date", "shift_id", "employee_id", "name", "short_name"}]}`。
//!   グループはその営業所の今のものと、期間の勤務割のシフト・期間の日のグループが指す消したもの ((`sort_order`, 名前) の順)。シフトはその営業所の
//!   今のものと、期間の勤務割が指す消したもの。`days` は期間の `manager_duty_days` の行だけ (日の順。無い日 = グループ未定)。
//!   `name` は社員の氏名、`short_name` は運行管理者の略称 (無ければ null)。entries は (日, シフトの順) の順
//! - `PUT /tenko/manager-roster` — 本文 `{"office_id", "group_id"?, "dates": ["YYYY-MM-DD", …] (1〜62 件), "entries": [{"shift_id", "employee_id" | null}] (1〜20 件。`group_id` を送ったときは 0〜20 件)}`
//!   → 204。日 × 組を 1 つの transaction で入れる (`employee_id` が null の組は消す)。「前の日を写す」「まとめて入れる」「人から入れる」は画面がこの口で行う。
//!   - `group_id` が uuid: その営業所の今のグループで、entries のシフトが全部そのグループのものであることを検め、`dates` の各日のグループを
//!     それにし (`manager_duty_days` を upsert)、その日の**ほかのグループ (消したシフト・グループなしも含む) の勤務割を消してから**入れる
//!   - `group_id` が null: `dates` の各日をグループ未定に戻し (`manager_duty_days` の行を消す)、その日の**グループの付いたシフトの勤務割を消す**。
//!     entries はグループなしのシフトだけ
//!   - `group_id` を送らない: 日のグループは変えない。entries の各シフトが `dates` の各日のグループのものであること (グループなしのシフトは、
//!     その日がグループ未定のときだけ) を検め、合わなければ全体を `invalid_day_group` で断る (`employee_id` が null の組も同じ)
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_text` (シフト・グループの名前 1〜20 文字)・`invalid_time` (`HH:MM` でない)・
//! `invalid_office` (同じテナントの営業所でない)・`invalid_group` (その営業所の今のグループでない)・
//! `invalid_shift` (その営業所の今のシフトでない。同じシフトが 2 つ。送った `group_id` のシフトでない)・
//! `invalid_day_group` (`group_id` を送らずに、日のグループと違うシフトを入れる)・
//! `invalid_employee` (在籍の運行管理者でない。[`crate::manager_short_names`] と同じ条件)・`invalid_date`・`too_many` (件数・日数の上限)。
//! dev の軸は持たない (略称と同じ)。ログ・エラー応答は固定の語だけ。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::{NaiveDate, NaiveTime};
use serde::{Deserialize, Deserializer, Serialize};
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
    #[serde(default)]
    pub group_id: Option<Uuid>,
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

#[derive(Debug, Deserialize)]
pub struct GroupInput {
    pub office_id: Option<Uuid>,
    pub name: String,
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group {
    pub id: Uuid,
    pub office_id: Uuid,
    pub name: String,
    pub sort_order: i32,
}

impl TxOutput for Group {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RosterGroup {
    #[serde(flatten)]
    pub group: Group,
    pub deleted: bool,
}

impl TxOutput for RosterGroup {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shift {
    pub id: Uuid,
    pub office_id: Uuid,
    pub group_id: Option<Uuid>,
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

/// 日のグループ (`manager_duty_days` の 1 行)
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Day {
    pub date: NaiveDate,
    pub group_id: Uuid,
}

impl TxOutput for Day {}

/// 勤務割の期間の中身
#[derive(Debug, Clone, PartialEq)]
pub struct Roster {
    pub groups: Vec<RosterGroup>,
    pub shifts: Vec<RosterShift>,
    pub days: Vec<Day>,
    pub entries: Vec<Entry>,
}

impl TxOutput for Roster {}

#[derive(Debug, Deserialize)]
pub struct RosterFilter {
    pub office_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RosterInput {
    pub office_id: Uuid,
    /// 送らない = `None` (グループの整理をしない)、`null` = `Some(None)` (グループなし)、uuid = `Some(Some(グループ))`
    #[serde(default, deserialize_with = "present")]
    pub group_id: Option<Option<Uuid>>,
    pub dates: Vec<String>,
    pub entries: Vec<EntryInput>,
}

#[derive(Debug, Deserialize)]
pub struct EntryInput {
    pub shift_id: Uuid,
    pub employee_id: Option<Uuid>,
}

/// 来ていた欄を `Some` で包む (`null` も「来ていた」として `Some(None)` にする)。来ていなければ `#[serde(default)]` の `None`
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Uuid>>, D::Error> {
    Option::<Uuid>::deserialize(d).map(Some)
}

/// 書かなかった理由 (400 の語)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Refused(pub &'static str);

impl TxOutput for Refused {}

/// シフトを書いた結果
#[derive(Debug, Clone, PartialEq)]
pub enum Saved {
    Done(Shift),
    /// 作る: 営業所が無い。書き換える: シフトが無い・消した
    Missing,
    /// `invalid_group`
    BadGroup,
}

impl TxOutput for Saved {}

/// シフトの欄 (`s` の別名で) — id・営業所・名前・始まり・終わり・順
macro_rules! shift_cols {
    () => {
        "s.id, s.office_id, s.name, s.start_time, s.end_time, s.sort_order, s.group_id"
    };
}

/// グループの欄 (`g` の別名で) — id・営業所・名前・順
macro_rules! group_cols {
    () => {
        "g.id, g.office_id, g.name, g.sort_order"
    };
}

pub mod sql {
    /// 営業所 (`company_name` = 結び付けた事業者の名前、事業者が無ければ営業所の旧 `company_name`)。営業所名 → 事業者名 → id の順
    pub const OFFICES: &str = "SELECT o.id, o.name, COALESCE(c.name, o.company_name) \
         FROM alc_api.tenko_offices o LEFT JOIN alc_api.tenko_companies c \
         ON c.tenant_id = o.tenant_id AND c.id = o.company_id \
         WHERE o.tenant_id = $1 ORDER BY o.name, COALESCE(c.name, o.company_name), o.id";
    pub const SHIFTS: &str = concat!(
        "SELECT ",
        shift_cols!(),
        " FROM alc_api.manager_shifts s WHERE s.tenant_id = $1 AND s.deleted_at IS NULL \
         ORDER BY s.office_id, s.sort_order, s.start_time, s.id"
    );
    pub const GROUPS: &str = concat!(
        "SELECT ",
        group_cols!(),
        " FROM alc_api.manager_shift_groups g WHERE g.tenant_id = $1 AND g.deleted_at IS NULL \
         ORDER BY g.office_id, g.sort_order, g.name, g.id"
    );
    /// シフトを作る営業所 ($2 が同じテナントの営業所なら、その id)
    pub const OFFICE_OF_NEW: &str =
        "SELECT id FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2";
    /// 書き換えるシフトの営業所 (無い・消したシフトなら行なし)
    pub const OFFICE_OF_SHIFT: &str = "SELECT office_id FROM alc_api.manager_shifts \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    /// $3 が null か、営業所 $2 の今のグループか
    pub const GROUP_OK: &str =
        "SELECT $3::uuid IS NULL OR EXISTS (SELECT 1 FROM alc_api.manager_shift_groups \
         WHERE tenant_id = $1 AND office_id = $2 AND id = $3 AND deleted_at IS NULL)";
    /// $2 = 営業所 (先に検めたもの)
    pub const CREATE: &str = concat!(
        "INSERT INTO alc_api.manager_shifts AS s (tenant_id, office_id, name, start_time, end_time, sort_order, group_id) \
         VALUES ($1, $2, $3, $4, $5, COALESCE($6, 0), $7) RETURNING ",
        shift_cols!()
    );
    pub const UPDATE: &str = concat!(
        "UPDATE alc_api.manager_shifts s SET name = $3, start_time = $4, end_time = $5, \
         sort_order = COALESCE($6, s.sort_order), group_id = $7, updated_at = now() \
         WHERE s.tenant_id = $1 AND s.id = $2 AND s.deleted_at IS NULL RETURNING ",
        shift_cols!()
    );
    /// 営業所が同じテナントに無ければ行を返さない
    pub const GROUP_CREATE: &str = concat!(
        "INSERT INTO alc_api.manager_shift_groups AS g (tenant_id, office_id, name, sort_order) \
         SELECT $1, id, $3, COALESCE($4, 0) FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2 RETURNING ",
        group_cols!()
    );
    pub const GROUP_UPDATE: &str = concat!(
        "UPDATE alc_api.manager_shift_groups g SET name = $3, sort_order = COALESCE($4, g.sort_order), \
         updated_at = now() WHERE g.tenant_id = $1 AND g.id = $2 AND g.deleted_at IS NULL RETURNING ",
        group_cols!()
    );
    /// グループと、その今のシフトを論理削除する。消したグループの数 (0 か 1) を返す
    pub const GROUP_DELETE: &str = "WITH g AS (UPDATE alc_api.manager_shift_groups SET deleted_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL RETURNING id), \
         s AS (UPDATE alc_api.manager_shifts SET deleted_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND group_id IN (SELECT id FROM g) AND deleted_at IS NULL) \
         SELECT count(*) FROM g";
    pub const DELETE: &str =
        "UPDATE alc_api.manager_shifts SET deleted_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    pub const OFFICE_EXISTS: &str =
        "SELECT EXISTS (SELECT 1 FROM alc_api.tenko_offices WHERE tenant_id = $1 AND id = $2)";
    /// その営業所の今のグループと、期間 ($3〜$4) の勤務割のシフト・日のグループが指す消したグループ
    pub const ROSTER_GROUPS: &str = concat!(
        "SELECT ",
        group_cols!(),
        ", g.deleted_at IS NOT NULL FROM alc_api.manager_shift_groups g \
         WHERE g.tenant_id = $1 AND g.office_id = $2 AND (g.deleted_at IS NULL OR EXISTS ( \
           SELECT 1 FROM alc_api.manager_duty_roster r \
           JOIN alc_api.manager_shifts s ON s.tenant_id = r.tenant_id AND s.id = r.shift_id \
           WHERE r.tenant_id = $1 AND s.group_id = g.id AND r.duty_date BETWEEN $3 AND $4) OR EXISTS ( \
           SELECT 1 FROM alc_api.manager_duty_days d \
           WHERE d.tenant_id = $1 AND d.office_id = $2 AND d.group_id = g.id AND d.duty_date BETWEEN $3 AND $4)) \
         ORDER BY g.sort_order, g.name, g.id"
    );
    /// 期間 ($3〜$4) の日のグループ (行の無い日 = グループ未定)
    pub const ROSTER_DAYS: &str = "SELECT duty_date, group_id FROM alc_api.manager_duty_days \
         WHERE tenant_id = $1 AND office_id = $2 AND duty_date BETWEEN $3 AND $4 ORDER BY duty_date";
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
    /// $3 のうち、その営業所の今のシフトの数 ($4 が true なら、グループが $5 (null = グループなし) のものだけ)
    pub const CURRENT_SHIFTS: &str = "SELECT count(*) FROM alc_api.manager_shifts \
         WHERE tenant_id = $1 AND office_id = $2 AND deleted_at IS NULL AND id = ANY ($3) \
         AND (NOT $4 OR group_id IS NOT DISTINCT FROM $5::uuid)";
    /// $4 が true なら、営業所 $2 の日 $3 の勤務割のうち、グループが $5 (null = グループなし) でないシフト (消したものも) の行を消す
    pub const CLEAR_OTHER_GROUPS: &str = "DELETE FROM alc_api.manager_duty_roster r USING alc_api.manager_shifts s \
         WHERE $4 AND r.tenant_id = $1 AND s.tenant_id = $1 AND s.id = r.shift_id AND s.office_id = $2 \
         AND r.duty_date = ANY ($3) AND s.group_id IS DISTINCT FROM $5::uuid";
    /// 日 $3 × シフト $4 のうち、シフトのグループが日のグループ (行が無ければ NULL = グループなし) と違う組の数
    pub const DAY_GROUP_MISMATCHES: &str = "SELECT count(*) FROM unnest($3::date[]) AS d (day) \
         CROSS JOIN alc_api.manager_shifts s \
         LEFT JOIN alc_api.manager_duty_days dd ON dd.tenant_id = $1 AND dd.office_id = $2 AND dd.duty_date = d.day \
         WHERE s.tenant_id = $1 AND s.id = ANY ($4) AND s.group_id IS DISTINCT FROM dd.group_id";
    /// 営業所 $2 の日 $3 のグループを $4 にする ($4 が null ならグループ未定 = 行を消す)
    pub const SET_DAYS: &str = "WITH gone AS (DELETE FROM alc_api.manager_duty_days \
         WHERE $4::uuid IS NULL AND tenant_id = $1 AND office_id = $2 AND duty_date = ANY ($3)) \
         INSERT INTO alc_api.manager_duty_days (tenant_id, office_id, duty_date, group_id) \
         SELECT $1, $2, d.day, $4 FROM unnest($3::date[]) AS d (day) WHERE $4::uuid IS NOT NULL \
         ON CONFLICT (tenant_id, office_id, duty_date) \
         DO UPDATE SET group_id = EXCLUDED.group_id, updated_at = now()";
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
        group_id: r.get(6),
    }
}

fn group(r: &Row) -> Group {
    Group {
        id: r.get(0),
        office_id: r.get(1),
        name: r.get(2),
        sort_order: r.get(3),
    }
}

/// 検めた後のシフトの欄
#[derive(Debug, Clone)]
pub struct ShiftFields {
    pub name: String,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub sort_order: Option<i32>,
    pub group_id: Option<Uuid>,
}

/// シフト・グループの名前 (前後の空白を落として 1〜20 文字)
fn check_name(name: String) -> Result<String, &'static str> {
    tidy(Some(name))
        .filter(|n| !too_long(n, 20))
        .ok_or("invalid_text")
}

pub fn check_shift(input: ShiftInput) -> Result<(Option<Uuid>, ShiftFields), &'static str> {
    let name = check_name(input.name)?;
    let (Some(start), Some(end)) = (parse_time(&input.start), parse_time(&input.end)) else {
        return Err("invalid_time");
    };
    let fields = ShiftFields {
        name,
        start,
        end,
        sort_order: input.sort_order,
        group_id: input.group_id,
    };
    Ok((input.office_id, fields))
}

/// 検めた後のグループの欄 (営業所, 名前, 順)
pub fn check_group(input: GroupInput) -> Result<(Option<Uuid>, String, Option<i32>), &'static str> {
    Ok((input.office_id, check_name(input.name)?, input.sort_order))
}

pub async fn list_shifts(
    pg: &mut PgClient,
    tenant_id: Uuid,
) -> Result<(Vec<Office>, Vec<Group>, Vec<Shift>), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let t = [(&tenant_id as _, Type::UUID)];
            let offices = tx.query_typed(sql::OFFICES, &t).await?;
            let groups = tx.query_typed(sql::GROUPS, &t).await?;
            let shifts = tx.query_typed(sql::SHIFTS, &t).await?;
            let offices = offices
                .iter()
                .map(|r| Office {
                    id: r.get(0),
                    name: r.get(1),
                    company_name: r.get(2),
                })
                .collect();
            let groups = groups.iter().map(group).collect();
            Ok((offices, groups, shifts.iter().map(shift).collect()))
        })
    })
    .await
}

/// 書く先。作る (営業所) か、書き換える (シフト・グループの id) か
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    New(Uuid),
    Existing(Uuid),
}

/// `New` は営業所に作る (営業所が無ければ Missing)。`Existing` は書き換える (無い・消したなら Missing)。
/// グループはそのシフトの営業所の今のものだけ (でなければ BadGroup)
pub async fn save_shift(
    pg: &mut PgClient,
    tenant_id: Uuid,
    target: Target,
    f: ShiftFields,
) -> Result<Saved, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (find, statement, key) = match target {
                Target::New(office) => (sql::OFFICE_OF_NEW, sql::CREATE, office),
                Target::Existing(id) => (sql::OFFICE_OF_SHIFT, sql::UPDATE, id),
            };
            let t = (&tenant_id as _, Type::UUID);
            let k = (&key as _, Type::UUID);
            let Some(office) = tx.query_typed_opt(find, &[t.clone(), k.clone()]).await? else {
                return Ok(Saved::Missing);
            };
            let office: Uuid = office.get(0);
            let g = (&f.group_id as _, Type::UUID);
            let ok = tx
                .query_typed_one(
                    sql::GROUP_OK,
                    &[t.clone(), (&office, Type::UUID), g.clone()],
                )
                .await?;
            if !ok.get::<_, bool>(0) {
                return Ok(Saved::BadGroup);
            }
            let row = tx
                .query_typed_one(
                    statement,
                    &[
                        t,
                        k,
                        (&f.name, Type::TEXT),
                        (&f.start, Type::TIME),
                        (&f.end, Type::TIME),
                        (&f.sort_order, Type::INT4),
                        g,
                    ],
                )
                .await?;
            Ok(Saved::Done(shift(&row)))
        })
    })
    .await
}

/// `New` は営業所に作る (営業所が無ければ None)。`Existing` は書き換える (無い・消したなら None)
pub async fn save_group(
    pg: &mut PgClient,
    tenant_id: Uuid,
    target: Target,
    name: String,
    sort_order: Option<i32>,
) -> Result<Option<Group>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let (statement, key) = match target {
                Target::New(office) => (sql::GROUP_CREATE, office),
                Target::Existing(id) => (sql::GROUP_UPDATE, id),
            };
            let row = tx
                .query_typed_opt(
                    statement,
                    &[
                        (&tenant_id, Type::UUID),
                        (&key, Type::UUID),
                        (&name, Type::TEXT),
                        (&sort_order, Type::INT4),
                    ],
                )
                .await?;
            Ok(row.as_ref().map(group))
        })
    })
    .await
}

/// グループとその今のシフトを消した (論理削除) なら true
pub async fn delete_group(pg: &mut PgClient, tenant_id: Uuid, id: Uuid) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let n = tx
                .query_typed_one(
                    sql::GROUP_DELETE,
                    &[(&tenant_id, Type::UUID), (&id, Type::UUID)],
                )
                .await?;
            Ok(n.get::<_, i64>(0) == 1)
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
) -> Result<Option<Roster>, Error> {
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
            let groups = tx.query_typed(sql::ROSTER_GROUPS, &span).await?;
            let shifts = tx.query_typed(sql::ROSTER_SHIFTS, &span).await?;
            let days = tx.query_typed(sql::ROSTER_DAYS, &span).await?;
            let entries = tx.query_typed(sql::ROSTER_ENTRIES, &span).await?;
            let groups = groups
                .iter()
                .map(|r| RosterGroup {
                    group: group(r),
                    deleted: r.get(4),
                })
                .collect();
            let shifts = shifts
                .iter()
                .map(|r| RosterShift {
                    shift: shift(r),
                    deleted: r.get(7),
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
            let days = days
                .iter()
                .map(|r| Day {
                    date: r.get(0),
                    group_id: r.get(1),
                })
                .collect();
            Ok(Some(Roster {
                groups,
                shifts,
                days,
                entries,
            }))
        })
    })
    .await
}

/// 検めた後の勤務割の書き込み (日は重ねない、シフトは重ならない)
#[derive(Debug, Clone)]
pub struct RosterWrite {
    pub office_id: Uuid,
    /// None = グループの整理をしない、Some(None) = グループなし、Some(Some(id)) = そのグループ
    pub group_id: Option<Option<Uuid>>,
    pub dates: Vec<NaiveDate>,
    pub entries: Vec<(Uuid, Option<Uuid>)>,
}

pub fn check_roster(input: RosterInput) -> Result<RosterWrite, &'static str> {
    // entries の 0 件は、日のグループだけを割り当てる (`group_id` を送った) ときだけ
    if input.dates.is_empty() || (input.entries.is_empty() && input.group_id.is_none()) {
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
        group_id: input.group_id,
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
            let tidy_groups = w.group_id.is_some();
            let group = w.group_id.flatten();
            let (flag, g) = ((&tidy_groups as _, Type::BOOL), (&group as _, Type::UUID));
            let ok = tx
                .query_typed_one(sql::GROUP_OK, &[t.clone(), o.clone(), g.clone()])
                .await?;
            if !ok.get::<_, bool>(0) {
                return Ok(Some(Refused("invalid_group")));
            }
            let shifts: Vec<Uuid> = w.entries.iter().map(|e| e.0).collect();
            let current = tx
                .query_typed_one(
                    sql::CURRENT_SHIFTS,
                    &[
                        t.clone(),
                        o.clone(),
                        (&shifts, Type::UUID_ARRAY),
                        flag.clone(),
                        g.clone(),
                    ],
                )
                .await?;
            if current.get::<_, i64>(0) != shifts.len() as i64 {
                return Ok(Some(Refused("invalid_shift")));
            }
            let days = (&w.dates as _, Type::DATE_ARRAY);
            if !tidy_groups {
                let off = tx
                    .query_typed_one(
                        sql::DAY_GROUP_MISMATCHES,
                        &[
                            t.clone(),
                            o.clone(),
                            days.clone(),
                            (&shifts, Type::UUID_ARRAY),
                        ],
                    )
                    .await?;
                if off.get::<_, i64>(0) != 0 {
                    return Ok(Some(Refused("invalid_day_group")));
                }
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
            if tidy_groups {
                tx.execute_typed(
                    sql::SET_DAYS,
                    &[t.clone(), o.clone(), days.clone(), g.clone()],
                )
                .await?;
            }
            tx.execute_typed(
                sql::CLEAR_OTHER_GROUPS,
                &[t.clone(), o, days.clone(), flag, g],
            )
            .await?;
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
        .route("/tenko/manager-shift-groups", post(group_create_handler))
        .route(
            "/tenko/manager-shift-groups/{id}",
            put(group_update_handler).delete(group_delete_handler),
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
        Ok((offices, groups, shifts)) => {
            Json(json!({ "offices": offices, "groups": groups, "shifts": shifts })).into_response()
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
        Target::New(office_id),
        fields,
    )
    .await;
    match got {
        Ok(Saved::Done(s)) => Ok((StatusCode::CREATED, Json(s)).into_response()),
        Ok(Saved::Missing) => Err(bad("invalid_office")),
        Ok(Saved::BadGroup) => Err(bad("invalid_group")),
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
        Target::Existing(id),
        fields,
    )
    .await;
    match got {
        Ok(Saved::Done(s)) => Ok(Json(s).into_response()),
        Ok(Saved::Missing) => Err(not_found()),
        Ok(Saved::BadGroup) => Err(bad("invalid_group")),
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

type GroupBody = Result<Json<GroupInput>, JsonRejection>;

fn group_body(input: GroupBody) -> Result<(Option<Uuid>, String, Option<i32>), Reject> {
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    check_group(input).map_err(bad)
}

async fn group_create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: GroupBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let (office_id, name, sort_order) = group_body(input)?;
    let office_id = office_id.ok_or(bad("invalid_office"))?;
    let got = save_group(
        &mut *state.pg.lock().await,
        tenant_id,
        Target::New(office_id),
        name,
        sort_order,
    )
    .await;
    match got {
        Ok(Some(g)) => Ok((StatusCode::CREATED, Json(g)).into_response()),
        Ok(None) => Err(bad("invalid_office")),
        Err(e) => Ok(state
            .db_fail("manager shift group save", &e)
            .into_response()),
    }
}

async fn group_update_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
    input: GroupBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let id = path_id(id)?;
    let (_, name, sort_order) = group_body(input)?;
    let got = save_group(
        &mut *state.pg.lock().await,
        tenant_id,
        Target::Existing(id),
        name,
        sort_order,
    )
    .await;
    match got {
        Ok(Some(g)) => Ok(Json(g).into_response()),
        Ok(None) => Err(not_found()),
        Err(e) => Ok(state
            .db_fail("manager shift group save", &e)
            .into_response()),
    }
}

async fn group_delete_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let id = path_id(id)?;
    let got = delete_group(&mut *state.pg.lock().await, tenant_id, id).await;
    match got {
        Ok(true) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => Err(not_found()),
        Err(e) => Ok(state
            .db_fail("manager shift group delete", &e)
            .into_response()),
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
        Ok(Some(r)) => Ok(Json(json!({
            "groups": r.groups,
            "shifts": r.shifts,
            "days": r.days,
            "entries": r.entries,
        }))
        .into_response()),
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
