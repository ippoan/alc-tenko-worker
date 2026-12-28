//! 携帯への電話の着信履歴 (alc-migrations 275 の `phone_calls`・`phone_call_phones`)。rust-alc-api には無い口。
//!
//! 点呼受付の PC に ESP32 (ippoan/hfp-webrtc-bridge) でつないだ携帯への着信を、画面 (alc-app) が自動で残す。
//! ESP32 をつないでいない電話の分は、画面から手で足す。**どの口も運行管理者席の鍵・admin・ログインした運行管理者だけ** (ほかは 403。[`guard`])。
//! 例外は、ESP32 をキオスクにつないだときの自動の書き込み 2 つ (`PUT /{id}` と、`relink` でない `history`)。**キオスクの鍵にはこの 2 つだけ**を開け、
//! 一覧・書き直し・削除は開けない。応答に番号や名前は入らない ([`record_guard`])。
//!
//! - `GET /tenko/phone-calls?from=&to=&limit=` — 鳴り始めの新しい順。`{"calls": [{"id", "source", "phone_mac",
//!   "caller_number", "caller_name", "memo", "started_at", "answered_at", "ended_at", "dev",
//!   "employee_id", "employee_name", "employee_code", "employee_department", "employee_office", "book_name", "tenko_kinds", "tenko_auto",
//!   "lineworks_match": "none" | "one" | "many" | null, "phone_contact_name", "sheet_date": "YYYY-MM-DD" | null, "sheet_vehicle": "3882" | null,
//!   "position": {"at", "address", "speed", "vehicle_name"} | null}],
//!   "phones": [{"phone_mac", "name"}], "dtako_updated_at": デジタコの位置の記録の一番新しい時刻 | null}`。`from` 以上・`to` 未満 (RFC 3339)、`limit` は既定 200・上限 1000
//! - `PUT /tenko/phone-calls/{id}` — 自動の行。id は画面が着信ごとに決め、鳴り始め・番号が分かった・出た・終わったのたびに
//!   同じ id で送る。本文 `{"phone_mac", "started_at", "caller_number"?, "answered_at"?, "ended_at"?}`。
//!   後から分かった値だけを足し、**一度入った値と、人が書いた名前・メモは変えない** (送り直し・順番の前後で壊れない)
//! - `POST /tenko/phone-calls` — 手入力 (201)。本文 `{"started_at", "phone_mac"?, "caller_number"?, "caller_name"?, "memo"?,
//!   "answered_at"?, "ended_at"?}`
//! - `PATCH /tenko/phone-calls/{id}` — 書き直し。本文は POST と同じ形で全部の欄。**自動の行は名前とメモだけ**を書き換える
//!   `"tenko_kinds"?` (何の点呼の電話か。`pre` = 始業・`mid` = 中間・`post` = 終業・`skip` = 点呼簿に登録しない の配列) は自動の行にも書け、送らなければ今のまま。
//!   `"tenko_auto": true` (画面が動態から自動で付けた印。alc-migrations 293) なら印だけを書き、ほかの欄は見ない。**人が付けた印は変えない** (そのまま 204)。
//!   無ければ人の印として残す。`"sheet_date"?` (点呼簿に載せる日付 `YYYY-MM-DD`。alc-migrations 284) も自動の行に書け、`""` で外す (着信の日に戻す)。送らなければ今のまま。
//!   `"sheet_vehicle"?` (点呼簿で手で選んだ車番。数字 10 桁まで。alc-migrations 294) も同じ形 (`""` で外す)
//! - `GET /tenko/phone-calls/{id}/positions` — かけてきた社員の、鳴り始めの前後 60 分の車両の位置 (時刻の順)。`{"points": [{"at",
//!   "latitude", "longitude", "address", "speed", "state", "vehicle_name"}]}`。着信が無い・消した = 404
//! - `DELETE /tenko/phone-calls/{id}` — 1 件を消す (204)。番号・名前・メモは DB からも値ごと消し、「どの携帯にいつ」だけを
//!   印付きで残す (携帯の履歴を読み直しても戻らないように)
//! - `POST /tenko/phone-calls/history` — 携帯の中の着信履歴 (ESP32 の HISTORY) で、記録の無い着信だけを足す
//!   (`{"added": 件数}`)。本文 `{"phone_mac", "calls": [{"started_at", "caller_number"?, "answered", "contact_name"?}]}` (200 件まで。
//!   超えたら `invalid_limit`)。同じ携帯で鳴り始めが前後 60 秒以内の行 (消したものも含む) が在れば記録済みとみなす。
//!   通話の長さは携帯から取れないので、出た着信は `ended_at` が無い。
//!   `contact_name` は携帯の連絡先の名前 (通話履歴の vCard の FN。手入力の `caller_name` とは別) で、`phone_contact_name` に残す。
//!   100 文字を超える分は切り、空は無し。記録済みの行 (同じ携帯・同じ番号・前後 60 秒、消した行を除く) にも入れ、変わっていれば
//!   書き換える (画面の「電話帳に登録」の名前の初期値。着信の行には出さない)
//!   本文が `{"relink": true}` なら何も足さず、社員だけを引き直す (`{"added": 0, "linked": 付いた・変わった行数}`。LINE WORKS に
//!   聞けなければ 502 `lineworks_unavailable`)。このときだけ、付いている社員も今の結び付きに付け替える (30 日以内の着信)
//! - `PUT /tenko/phone-call-phones/{mac}` — 携帯の名前 `{"name"}`。空なら消す (204)
//!
//! ## かけてきた社員 (`employee_id`、alc-migrations 276)
//!
//! 番号が入った書き込みの後に、[`link`] が LINE WORKS のメンバーの番号 (ippoan/alc-lineworks-worker の by-phone の口) と、血圧の通知の
//! 設定 (`bp_notify_settings`) の「社員 ⇔ LINE WORKS」で引いて残す。1 人に決まらなければ空のまま。社員の番号の一覧はこちらに写さない。
//! 引けなくても着信の記録は失敗にせず、足してから 7 日以内の行は次の着信のときと、結び付きを変えた直後の履歴の取得で引き直す。一度決まった社員は変えない
//! (番号の持ち主が後で変わっても、過去の着信はそのまま)。着信を消す・手入力の番号を書き直すと、社員も消える。
//!
//! **番号が LINE WORKS に在ったか** (`lineworks_match`、alc-migrations 281) も、引くたびに番号ごとに残す: `none` = 居ない /
//! `one` = 1 人 / `many` = 2 人以上が同じ番号 / NULL = まだ引いていない。誰の番号か (userId) は残さない。引けなかった回は変えない。
//! 着信を消す・番号を書き直すと NULL に戻る。
//!
//! ## 電話の時の位置と速度 (`position`・`positions`)
//!
//! デジタコの今の位置の記録 (`alc_api.dtakologs`。読むだけ) から、乗務員名の頭の `(社員番号)` で結び付ける ([`logs`])。一覧は前後 15 分で
//! 一番近い 1 行。着信には残さないので、記録の在る 7 日以内の着信だけ。社員の決まっていない・社員番号の無い着信には無い。
//! 一覧で引けなくても、一覧は返す (`position`・`dtako_updated_at` は null)。
//!
//! ## 名前の付かない着信の知らせ (`name_notified_at`、alc-migrations 277)
//!
//! 番号が在るのに社員と結び付かなかった着信 (LINE WORKS に無い番号も) は、社員を引いた後に [`notify_unlinked`] が notify のグループ
//! 「着信の名前なし」([`NOTICE_GROUP`]) の人へ LINE WORKS で 1 通にまとめて知らせる。グループ・宛先が無ければ送らない (印も付けない)。
//! **着信 1 件につき 1 回** (同じ番号でも着信のたび): 先に印を付け、付けられた着信だけを送る。誰にも送れなければ印を外し、次の着信で
//! 送り直す。足してから 7 日以内の行だけ。番号の持ち主を引けなかった回は送らない (次の回に送る)。
//! 人が名前を書いた番号・電話帳 ([`crate::phone_book`]) に在る番号・番号の無い着信・dev の行は知らせない。送れなくても、着信の記録と社員の結び付けの応答は変えない。
//!
//! 検める欄 (400 `{"error": "<語>"}`): `invalid_body`・`invalid_query`・`invalid_limit`・`invalid_phone`・`invalid_number`・
//! `invalid_text` (名前 100 文字・メモ 2000 文字まで)・`invalid_time` (鳴り始め ≦ 出た ≦ 終わり)・`invalid_tenko_kinds`・`invalid_sheet_date`・`invalid_sheet_vehicle`。
//!
//! dev端末 (`X-Device-Dev: 1`) の行は `dev = true` で残す。この表は dev の軸 (RLS) を持たない。
//! 電話番号・名前・メモ・位置は個人情報なので、ログ・エラー応答は固定の語だけ。

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use alc_core_wasm::device_dev::DEVICE_ROLE_HEADER;
use alc_core_wasm::{AuthUser, DeviceDevSlot, TenantId};
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, Timelike, Utc};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_postgres::types::Type;
use tokio_postgres::{Error, Row};
use uuid::Uuid;

use crate::filing::{error as status_error, is_admin};
use crate::mail::jst_time;
use crate::AppState;

/// LINE WORKS の Worker の口。番号の持ち主を引く・知らせを送る (worker では Service Binding `ALC_LINEWORKS`、テストでは偽物)
pub trait PhoneOwners: Send + Sync {
    /// `path` ([`BY_PHONE_PATH`]・[`MESSAGES_PATH`]) へ `X-Tenant-ID` を付けて POST する。応答の (status, 本文)。届かなければ段の固定の語
    fn post(
        &self,
        tenant_id: String,
        path: &'static str,
        body: String,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), &'static str>>;
}

pub type SharedPhoneOwners = Arc<dyn PhoneOwners>;

pub const BY_PHONE_PATH: &str = "/api/internal/lineworks/users/by-phone";
/// 1 人へ 1 通送る口 (成功は 204)
pub const MESSAGES_PATH: &str = "/api/internal/lineworks/messages";

/// 名前の付かない着信を知らせる宛先のグループ (テナントごとに notify の画面で作る)
pub const NOTICE_GROUP: &str = "着信の名前なし";
/// 知らせの 1 通に載せる着信の数 (長すぎて送れない失敗を繰り返さないため)
pub const MAX_NOTICE_LINES: usize = 20;

#[derive(Deserialize)]
pub(crate) struct Owners {
    pub(crate) users: Vec<Owner>,
    /// 2 人以上が同じ番号 (送ったまま)。古い alc-lineworks の応答には無い
    shared: Option<Vec<String>>,
}

impl Owners {
    /// 番号が LINE WORKS に在ったか ([`Call::lineworks_match`])。`shared` の無い応答では、持ち主の決まらない番号が
    /// 「居ない」のか「2 人以上」なのか分からないので None
    fn lineworks_match(&self, number: &str) -> Option<&'static str> {
        if self.users.iter().any(|o| o.number == number) {
            return Some("one");
        }
        let many = self.shared.as_ref()?.iter().any(|n| n == number);
        Some(if many { "many" } else { "none" })
    }
}

/// 番号 (送ったまま) と、持ち主の LINE WORKS の userId・名前
#[derive(Deserialize)]
pub(crate) struct Owner {
    pub(crate) number: String,
    pub(crate) user_id: String,
    /// 古い alc-lineworks の応答には無い
    pub(crate) name: Option<String>,
}

/// 知らせる着信 1 件 (印を付けた行)
#[derive(Debug, Clone)]
pub struct Unnamed {
    pub id: Uuid,
    pub number: String,
    pub started_at: DateTime<Utc>,
    /// 携帯に付けた名前
    pub phone: Option<String>,
    /// [`Call::lineworks_match`] と同じ
    pub lineworks_match: Option<String>,
    /// この 1 行にまとめた着信の数 (着信のたびの知らせでは 1)
    pub count: i64,
}

impl TxOutput for Unnamed {}

impl Unnamed {
    /// id・番号・時刻・携帯の名前・LINE WORKS に在ったか・数 の順の行
    pub(crate) fn read(r: &Row) -> Self {
        Self {
            id: r.get(0),
            number: r.get(1),
            started_at: r.get(2),
            phone: r.get(3),
            lineworks_match: r.get(4),
            count: r.get(5),
        }
    }
}

/// 着信に付ける「何の点呼の電話か」(始業・中間・終業) と「点呼簿に登録しない」(skip。alc-migrations 286)。この順に並べる
pub const TENKO_KINDS: [&str; 4] = ["pre", "mid", "post", "skip"];

/// 位置を出す着信の古さの上限 (日。記録の残る長さ)
pub const POSITION_DAYS: i64 = 7;
/// 一覧に出す位置を探す幅 (鳴り始めの前後の分)
const NEAR_MINUTES: i64 = 15;
/// 1 件の着信の位置を出す幅 (鳴り始めの前後の分)
const AROUND_MINUTES: i64 = 60;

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
    /// [`TENKO_KINDS`] の幾つか (PATCH だけが書く。None = 今のまま)
    pub tenko_kinds: Option<Vec<String>>,
    /// `tenko_kinds` は画面が自動で付けた物か (PATCH だけが見る)
    #[serde(default)]
    pub tenko_auto: bool,
    /// 点呼簿に載せる日付 `YYYY-MM-DD` (PATCH だけが書く。None = 今のまま、`""` = 外す)
    pub sheet_date: Option<String>,
    /// 点呼簿で手で選んだ車番 (PATCH だけが書く。None = 今のまま、`""` = 外す)
    pub sheet_vehicle: Option<String>,
}

/// 携帯の中の履歴 1 件
#[derive(Debug, Deserialize)]
pub struct HistoryCall {
    pub started_at: DateTime<Utc>,
    pub caller_number: Option<String>,
    pub answered: bool,
    /// 携帯の連絡先の名前 (vCard の FN)。手入力の名前 (`caller_name`) とは別
    #[serde(default)]
    pub contact_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HistoryInput {
    #[serde(default)]
    pub phone_mac: String,
    #[serde(default)]
    pub calls: Vec<HistoryCall>,
    /// 着信を足さずに、社員だけを引き直す (画面の「名前を取り直す」)
    #[serde(default)]
    pub relink: bool,
}

/// 携帯の連絡先の名前の文字数の上限 (`phone_calls.phone_contact_name` の CHECK)
pub const MAX_CONTACT_NAME: usize = 100;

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
    pub employee_id: Option<Uuid>,
    pub employee_name: Option<String>,
    pub employee_code: Option<String>,
    /// 社員の営業所
    pub employee_department: Option<String>,
    /// 営業所の略称 ([`crate::office_short_names`])
    pub employee_office: Option<String>,
    /// 電話帳の名前
    pub book_name: Option<String>,
    pub tenko_kinds: Vec<String>,
    /// 印は画面が自動で付けた物か (false = 人が付けた)
    pub tenko_auto: bool,
    /// 番号が LINE WORKS に在ったか (最後に引いた結果。`none`・`one`・`many`)。まだ引いていなければ None
    pub lineworks_match: Option<String>,
    /// 携帯の連絡先の名前 (携帯の履歴から。電話帳に登録するときの名前の初期値)
    pub phone_contact_name: Option<String>,
    /// 点呼簿に載せる日付 (`YYYY-MM-DD`)。None は着信の日のまま
    pub sheet_date: Option<String>,
    /// 点呼簿で手で選んだ車番。None は運行・位置から決まる車のまま
    pub sheet_vehicle: Option<String>,
    /// 鳴り始めに一番近い、車両の位置
    pub position: Option<Position>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Position {
    pub at: DateTime<Utc>,
    /// GPS が取れていなければ None (車両は分かる)
    pub address: Option<String>,
    /// km/h
    pub speed: f32,
    pub vehicle_name: String,
}

/// 車両の位置の記録 1 行
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    pub at: DateTime<Utc>,
    /// 十進度。GPS が取れていなければ None
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub address: Option<String>,
    /// km/h
    pub speed: f32,
    /// 運転・休憩 など (`all_state` の列。`state` の列ではない)
    pub state: Option<String>,
    pub vehicle_name: String,
}

/// 位置を引く社員番号と、時刻の範囲 (どちらの端も含む。記録と同じ [`log_time`] の形)
#[derive(Debug, PartialEq)]
pub struct Window {
    pub(crate) code: String,
    pub(crate) from: String,
    pub(crate) to: String,
}

/// 何番目の [`Window`] のものかを付けた行
struct Log(usize, Point);

impl TxOutput for Log {}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Phone {
    pub phone_mac: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallList {
    pub calls: Vec<Call>,
    pub phones: Vec<Phone>,
    /// デジタコの位置の記録の一番新しい時刻
    pub dtako_updated_at: Option<DateTime<Utc>>,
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
pub(crate) fn tidy(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// `max` 文字を超えるか、DB に入らない文字を含む
pub(crate) fn too_long(s: &str, max: usize) -> bool {
    s.chars().count() > max || s.contains('\0')
}

pub(crate) fn in_jst(t: DateTime<Utc>) -> DateTime<FixedOffset> {
    t.with_timezone(&FixedOffset::east_opt(9 * 3600).expect("+09:00"))
}

/// 位置の記録の時刻の形 (`2026-12-20T18:05:00+09:00`)
fn log_time(t: DateTime<Utc>) -> String {
    in_jst(t).format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// `at` の `before` 前から `after` 後までの範囲。社員番号が無い・`at` が [`POSITION_DAYS`] より古ければ None
fn span(
    at: DateTime<Utc>,
    code: Option<&str>,
    now: DateTime<Utc>,
    before: Duration,
    after: Duration,
) -> Option<Window> {
    let code = code.filter(|c| !c.is_empty())?;
    (at >= now - Duration::days(POSITION_DAYS)).then(|| Window {
        code: code.to_owned(),
        from: log_time(at - before),
        to: log_time(at + after),
    })
}

/// 着信の前後 `minutes` 分の範囲
pub fn window(
    started_at: DateTime<Utc>,
    code: Option<&str>,
    now: DateTime<Utc>,
    minutes: i64,
) -> Option<Window> {
    let side = Duration::minutes(minutes);
    span(started_at, code, now, side, side)
}

/// `at` の日 (日本時間) の 0:00:00 から 23:59:59 まで
pub fn day_window(at: DateTime<Utc>, code: Option<&str>, now: DateTime<Utc>) -> Option<Window> {
    let since = Duration::seconds(in_jst(at).num_seconds_from_midnight().into());
    let last = Duration::seconds(24 * 3600 - 1);
    span(at, code, now, since, last - since)
}

/// 点呼の印を [`TENKO_KINDS`] の順に揃える。知らない印が在れば Err
pub(crate) fn tidy_kinds(kinds: &[String]) -> Result<Vec<String>, &'static str> {
    if kinds.iter().any(|k| !TENKO_KINDS.contains(&k.as_str())) {
        return Err("invalid_tenko_kinds");
    }
    let on = |k: &&str| kinds.iter().any(|v| v == k);
    Ok(TENKO_KINDS
        .into_iter()
        .filter(on)
        .map(str::to_owned)
        .collect())
}

/// 記録の緯度・経度 (度分の整数。`32156675` = 32 度 15.6675 分) を十進度に。0 は位置なし
pub fn degrees(v: f64) -> Option<f64> {
    let deg = (v / 1e6).trunc();
    (v != 0.0).then(|| deg + (v - deg * 1e6) / 1e4 / 60.0)
}

/// 点呼簿に載せる日付を検める。`""` (外す) と、0 埋めの `YYYY-MM-DD` で実在する日だけを通す
pub(crate) fn check_sheet_date(date: Option<String>) -> Result<Option<String>, &'static str> {
    let ok = |d: &str| {
        d.is_empty() || (d.len() == 10 && NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
    };
    match date {
        Some(d) if !ok(&d) => Err("invalid_sheet_date"),
        d => Ok(d),
    }
}

/// 点呼簿で手で選んだ車番を検める。`""` (外す) と、数字 10 桁までを通す
pub(crate) fn check_sheet_vehicle(key: Option<String>) -> Result<Option<String>, &'static str> {
    match key {
        Some(k) if k.len() > 10 || !k.bytes().all(|b| b.is_ascii_digit()) => {
            Err("invalid_sheet_vehicle")
        }
        k => Ok(k),
    }
}

/// 本文を整えて検める
pub fn check(input: CallInput) -> Result<CallInput, &'static str> {
    let c = CallInput {
        tenko_kinds: input.tenko_kinds.as_deref().map(tidy_kinds).transpose()?,
        sheet_date: check_sheet_date(input.sheet_date)?,
        sheet_vehicle: check_sheet_vehicle(input.sheet_vehicle)?,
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
    let over = |v: &Option<String>, max: usize| v.as_deref().is_some_and(|s| too_long(s, max));
    if over(&c.caller_name, 100) || over(&c.memo, 2000) {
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

/// 位置の記録 `l` が、社員番号 `w.code` の人のものか (乗務員名の頭の `(社員番号)`)
macro_rules! driver_matches {
    () => {
        "starts_with(l.driver_name, '(' || w.code || ')')"
    };
}
pub(crate) use driver_matches;

pub mod sql {
    use crate::office_short_names::short_name_join;
    use crate::phone_book::dial;

    /// 社員は、後から削除済みになっても紐づけ済みの行には名前を出す
    pub const LIST: &str = concat!(
        "SELECT c.id, c.source, c.phone_mac, c.caller_number, c.caller_name, c.memo, \
         c.started_at, c.answered_at, c.ended_at, c.dev, c.employee_id, e.name, e.code, e.department, b.name, c.tenko_kinds, s.short_name, c.lineworks_match, c.phone_contact_name, \
         c.sheet_date::text, c.tenko_auto, c.sheet_vehicle \
         FROM alc_api.phone_calls c \
         LEFT JOIN alc_api.employees e ON e.tenant_id = c.tenant_id AND e.id = c.employee_id ",
        short_name_join!(),
        " LEFT JOIN alc_api.phone_book b ON b.tenant_id = c.tenant_id AND b.number = ",
        dial!("c.caller_number"),
        " WHERE c.tenant_id = $1 AND c.deleted_at IS NULL \
           AND ($2::timestamptz IS NULL OR c.started_at >= $2) \
           AND ($3::timestamptz IS NULL OR c.started_at < $3) \
         ORDER BY c.started_at DESC, c.id DESC LIMIT $4"
    );
    /// 位置の記録の一番新しい時刻 (索引の端の 1 行)。GPS の無い行の `2020-01-01…` は数えない
    pub const LOGS_UPDATED: &str = "SELECT data_date_time FROM alc_api.dtakologs \
         WHERE tenant_id = $1 AND data_date_time >= '2020-01-02' \
         ORDER BY data_date_time DESC LIMIT 1";
    /// 1 件の着信の鳴り始めと、社員番号
    pub const CALLER: &str = "SELECT c.started_at, e.code FROM alc_api.phone_calls c \
         LEFT JOIN alc_api.employees e ON e.tenant_id = c.tenant_id AND e.id = c.employee_id \
         WHERE c.tenant_id = $1 AND c.id = $2 AND c.deleted_at IS NULL";
    /// 位置の記録。$2 = 社員番号、$3・$4 = 時刻の範囲。`data_date_time` は文字列の列なので、索引が効くよう同じ形の文字列で比べる
    pub const LOGS: &str = concat!(
        "SELECT w.n, l.data_date_time, l.gps_latitude, l.gps_longitude, \
           NULLIF(concat(l.address_disp_p, l.address_disp_c), ''), l.speed, NULLIF(l.all_state, ''), l.vehicle_name \
         FROM unnest($2::text[], $3::text[], $4::text[]) WITH ORDINALITY AS w(code, t0, t1, n) \
         JOIN alc_api.dtakologs l ON l.tenant_id = $1 \
           AND l.data_date_time >= w.t0 AND l.data_date_time <= w.t1 \
           AND ",
        driver_matches!(),
        " ORDER BY w.n, l.data_date_time, l.vehicle_cd"
    );
    /// ログインした人 ($2) に LINE WORKS で結び付いた社員の役割に manager / admin が在るか (削除した社員は数えない)
    pub const LINKED_MANAGER: &str = "SELECT EXISTS (SELECT 1 FROM alc_api.users u \
         JOIN alc_api.bp_notify_settings s ON s.tenant_id = u.tenant_id AND s.lineworks_user_id = u.lineworks_id \
         JOIN alc_api.employees e ON e.tenant_id = s.tenant_id AND e.id = s.employee_id AND e.deleted_at IS NULL \
         WHERE u.tenant_id = $1 AND u.id = $2 AND e.role && ARRAY['manager', 'admin']::text[])";
    pub const PHONES: &str = "SELECT phone_mac, name FROM alc_api.phone_call_phones \
         WHERE tenant_id = $1 ORDER BY name, phone_mac";
    /// 自動の行: 無ければ足し、在れば空いている欄だけを埋める。時刻の前後が合わない値は入れない。
    /// 返すのは「この書き込みで番号が初めて入ったか」
    pub const UPSERT_AUTO: &str = "WITH old AS (SELECT caller_number FROM alc_api.phone_calls \
           WHERE tenant_id = $1 AND id = $2) \
         INSERT INTO alc_api.phone_calls AS c \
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
         WHERE c.tenant_id = $1 AND c.source = 'auto' AND c.deleted_at IS NULL \
         RETURNING c.caller_number IS NOT NULL AND (SELECT caller_number FROM old) IS NULL";
    pub const INSERT_MANUAL: &str = "INSERT INTO alc_api.phone_calls \
         (tenant_id, source, phone_mac, caller_number, caller_name, memo, started_at, answered_at, ended_at, dev) \
         VALUES ($1, 'manual', $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id";
    /// 書き直し。自動の行は名前とメモだけ。番号が変わったら社員・LINE WORKS に在ったか・知らせた印・携帯の連絡先の名前を外す。返すのは「別の番号が入ったか」
    pub const EDIT: &str =
        "WITH old AS (SELECT caller_number FROM alc_api.phone_calls WHERE tenant_id = $1 AND id = $2) \
         UPDATE alc_api.phone_calls SET caller_name = $3, memo = $4, updated_at = now(), \
           tenko_kinds = COALESCE($10, tenko_kinds), tenko_auto = tenko_auto AND $10::text[] IS NULL, \
           sheet_date = CASE WHEN $11::text IS NULL THEN sheet_date ELSE NULLIF($11, '')::date END, \
           sheet_vehicle = CASE WHEN $12::text IS NULL THEN sheet_vehicle ELSE NULLIF($12, '') END, \
           phone_mac = CASE source WHEN 'manual' THEN $5 ELSE phone_mac END, \
           caller_number = CASE source WHEN 'manual' THEN $6 ELSE caller_number END, \
           employee_id = CASE WHEN source = 'manual' AND caller_number IS DISTINCT FROM $6 \
             THEN NULL ELSE employee_id END, \
           name_notified_at = CASE WHEN source = 'manual' AND caller_number IS DISTINCT FROM $6 \
             THEN NULL ELSE name_notified_at END, \
           lineworks_match = CASE WHEN source = 'manual' AND caller_number IS DISTINCT FROM $6 \
             THEN NULL ELSE lineworks_match END, \
           phone_contact_name = CASE WHEN source = 'manual' AND caller_number IS DISTINCT FROM $6 \
             THEN NULL ELSE phone_contact_name END, \
           started_at = CASE source WHEN 'manual' THEN $7 ELSE started_at END, \
           answered_at = CASE source WHEN 'manual' THEN $8 ELSE answered_at END, \
           ended_at = CASE source WHEN 'manual' THEN $9 ELSE ended_at END \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL \
         RETURNING caller_number IS NOT NULL \
           AND caller_number IS DISTINCT FROM (SELECT caller_number FROM old)";
    /// 自動の印。印の無い行と、前に自動で付けた行だけを書き換える (空なら外す)
    pub const SET_AUTO_KINDS: &str = "UPDATE alc_api.phone_calls \
         SET tenko_kinds = $3, tenko_auto = cardinality($3) > 0, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL AND (tenko_auto OR tenko_kinds = '{}')";
    pub const DELETE: &str =
        "UPDATE alc_api.phone_calls SET deleted_at = now(), updated_at = now(), \
           caller_number = NULL, caller_name = NULL, memo = NULL, employee_id = NULL, \
           tenko_kinds = '{}', tenko_auto = false, lineworks_match = NULL, phone_contact_name = NULL \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL";
    /// 携帯の履歴のうち、記録の無い着信だけを足す
    pub const ADD_HISTORY: &str = "INSERT INTO alc_api.phone_calls \
         (tenant_id, source, phone_mac, caller_number, started_at, answered_at, ended_at, dev, phone_contact_name) \
         SELECT $1, 'auto', $2, h.number, h.at, CASE WHEN h.answered THEN h.at END, \
           CASE WHEN NOT h.answered THEN h.at END, $6, h.name \
         FROM unnest($3::timestamptz[], $4::text[], $5::bool[], $7::text[]) AS h(at, number, answered, name) \
         WHERE NOT EXISTS (SELECT 1 FROM alc_api.phone_calls c \
           WHERE c.tenant_id = $1 AND c.phone_mac = $2 \
             AND c.started_at BETWEEN h.at - interval '60 seconds' AND h.at + interval '60 seconds')";
    /// 記録済みの着信 (ライブで残した行など。同じ携帯・同じ番号・前後 60 秒) に、携帯の連絡先の名前 ($5) を入れる。
    /// 消した行・番号の無い着信・名前の無い履歴は触らない。名前が変わっていれば書き換える
    pub const FILL_CONTACT_NAME: &str =
        "UPDATE alc_api.phone_calls c SET phone_contact_name = h.name, updated_at = now() \
         FROM unnest($3::timestamptz[], $4::text[], $5::text[]) AS h(at, number, name) \
         WHERE c.tenant_id = $1 AND c.phone_mac = $2 AND c.deleted_at IS NULL \
           AND h.name IS NOT NULL AND h.number IS NOT NULL \
           AND c.caller_number = h.number \
           AND c.phone_contact_name IS DISTINCT FROM h.name \
           AND c.started_at BETWEEN h.at - interval '60 seconds' AND h.at + interval '60 seconds'";
    /// 引く番号。ふだん ($2 = false) は社員がまだ決まっていない、足してから 7 日以内の行 (携帯の履歴から足した古い着信も入る)。
    /// 頼まれたとき ($2 = true) は、決まっていない行の全部と 30 日以内の着信
    pub const UNLINKED: &str = "SELECT DISTINCT caller_number FROM alc_api.phone_calls \
         WHERE tenant_id = $1 AND deleted_at IS NULL AND caller_number IS NOT NULL \
           AND ((employee_id IS NULL AND ($2 OR created_at > now() - interval '7 days')) \
             OR ($2 AND started_at > now() - interval '30 days'))";
    /// 「社員 ⇔ LINE WORKS」の結び付きが、この 10 分の間に変わったか (携帯の履歴は 5 分おきに届くので、変えた後に必ず 1 回は当たる)
    pub const SETTINGS_CHANGED: &str = "SELECT EXISTS (SELECT 1 FROM alc_api.bp_notify_settings \
         WHERE tenant_id = $1 AND lineworks_user_id IS NOT NULL AND updated_at > now() - interval '10 minutes')";
    /// 番号 ($2) の持ち主の LINE WORKS の userId ($3) から、社員を残す。問い合わせの間に消えた・番号が変わった・決まった行は触らない
    pub const LINK: &str = "UPDATE alc_api.phone_calls c SET employee_id = e.id, updated_at = now() \
         FROM unnest($2::text[], $3::text[]) AS o(number, user_id) \
         JOIN alc_api.bp_notify_settings s ON s.tenant_id = $1 AND s.lineworks_user_id = o.user_id \
         JOIN alc_api.employees e ON e.tenant_id = s.tenant_id AND e.id = s.employee_id AND e.deleted_at IS NULL \
         WHERE c.tenant_id = $1 AND c.deleted_at IS NULL AND c.caller_number = o.number \
           AND ((c.employee_id IS NULL AND ($4 OR c.created_at > now() - interval '7 days')) \
             OR ($4 AND c.employee_id <> e.id AND c.started_at > now() - interval '30 days'))";
    /// 番号 ($2) が LINE WORKS に在ったか ($3) を、その番号の着信の全部に残す。分からない番号・変わらない行は触らない
    pub const SET_MATCH: &str =
        "UPDATE alc_api.phone_calls c SET lineworks_match = o.found, updated_at = now() \
         FROM unnest($2::text[], $3::text[]) AS o(number, found) \
         WHERE c.tenant_id = $1 AND c.deleted_at IS NULL AND c.caller_number = o.number \
           AND c.lineworks_match IS DISTINCT FROM o.found AND o.found IS NOT NULL";
    /// 名前の付かない着信を知らせる宛先 ($2 = グループの名前)
    pub const NOTICE_RECIPIENTS: &str = "SELECT DISTINCT r.lineworks_user_id \
         FROM alc_api.notify_groups g \
         JOIN alc_api.notify_recipient_groups m ON m.group_id = g.id \
         JOIN alc_api.notify_recipients r ON r.id = m.recipient_id \
         WHERE g.tenant_id = $1 AND r.tenant_id = $1 AND g.name = $2 \
           AND r.enabled AND r.lineworks_user_id IS NOT NULL ORDER BY 1";
    /// 知らせる着信に印を付ける。$2 = 引いた番号の全部、$3 = その持ち主の LINE WORKS の userId (居なければ NULL)、
    /// $4 = 番号が LINE WORKS に在ったか。
    /// 知らせたかは着信ごとに、人が名前を書いたかは番号ごとに見る。問い合わせの間に入った、社員の居る番号の着信は除く
    pub const CLAIM_NOTICE: &str = concat!(
        "UPDATE alc_api.phone_calls c SET name_notified_at = now() \
         FROM unnest($2::text[], $3::text[], $4::text[]) AS o(number, user_id, found) \
         WHERE c.tenant_id = $1 AND c.caller_number = o.number AND c.deleted_at IS NULL \
           AND NOT c.dev AND c.employee_id IS NULL AND c.name_notified_at IS NULL \
           AND c.created_at > now() - interval '7 days' \
           AND NOT EXISTS (SELECT 1 FROM alc_api.phone_calls p \
             WHERE p.tenant_id = $1 AND p.caller_number = o.number AND p.deleted_at IS NULL \
               AND p.caller_name IS NOT NULL) \
           AND NOT EXISTS (SELECT 1 FROM alc_api.phone_book b \
             WHERE b.tenant_id = $1 AND b.number = ",
        dial!("o.number"),
        ") AND NOT EXISTS (SELECT 1 FROM alc_api.bp_notify_settings s \
             JOIN alc_api.employees e ON e.tenant_id = s.tenant_id AND e.id = s.employee_id \
             WHERE s.tenant_id = $1 AND s.lineworks_user_id = o.user_id AND e.deleted_at IS NULL) \
         RETURNING c.id, c.caller_number, c.started_at, \
           (SELECT n.name FROM alc_api.phone_call_phones n \
             WHERE n.tenant_id = $1 AND n.phone_mac = c.phone_mac), \
           o.found, 1::bigint"
    );
    pub const RELEASE_NOTICE: &str = "UPDATE alc_api.phone_calls SET name_notified_at = NULL \
         WHERE tenant_id = $1 AND id = ANY($2)";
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
                    employee_id: r.get(10),
                    employee_name: r.get(11),
                    employee_code: r.get(12),
                    employee_department: r.get(13),
                    book_name: r.get(14),
                    tenko_kinds: r.get(15),
                    employee_office: r.get(16),
                    lineworks_match: r.get(17),
                    phone_contact_name: r.get(18),
                    sheet_date: r.get(19),
                    tenko_auto: r.get(20),
                    sheet_vehicle: r.get(21),
                    position: None,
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
            Ok(CallList {
                calls,
                phones,
                dtako_updated_at: None,
            })
        })
    })
    .await
}

/// 位置の記録を引く (範囲の順、その中は時刻の順)
async fn logs(pg: &mut PgClient, tenant_id: Uuid, windows: Vec<Window>) -> Result<Vec<Log>, Error> {
    if windows.is_empty() {
        return Ok(Vec::new());
    }
    let (mut codes, mut from, mut to) = (Vec::new(), Vec::new(), Vec::new());
    for w in windows {
        codes.push(w.code);
        from.push(w.from);
        to.push(w.to);
    }
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::LOGS,
                    &[
                        (&tenant_id, Type::UUID),
                        (&codes, Type::TEXT_ARRAY),
                        (&from, Type::TEXT_ARRAY),
                        (&to, Type::TEXT_ARRAY),
                    ],
                )
                .await?;
            Ok(rows
                .iter()
                .filter_map(|r| {
                    let at = DateTime::parse_from_rfc3339(r.get(1)).ok()?;
                    let point = Point {
                        at: at.to_utc(),
                        latitude: degrees(r.get(2)),
                        longitude: degrees(r.get(3)),
                        address: r.get(4),
                        speed: r.get(5),
                        state: r.get(6),
                        vehicle_name: r.get(7),
                    };
                    Some(Log(r.get::<_, i64>(0) as usize - 1, point))
                })
                .collect())
        })
    })
    .await
}

/// デジタコの位置の記録の一番新しい時刻
async fn logs_updated(pg: &mut PgClient, tenant_id: Uuid) -> Result<Option<DateTime<Utc>>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_opt(sql::LOGS_UPDATED, &[(&tenant_id, Type::UUID)])
                .await?;
            let at = row.and_then(|r| DateTime::parse_from_rfc3339(r.get(0)).ok());
            Ok(at.map(|at| at.to_utc()))
        })
    })
    .await
}

/// 着信の一覧に、鳴り始めに一番近い位置を足す
pub async fn add_positions(
    pg: &mut PgClient,
    tenant_id: Uuid,
    calls: &mut [Call],
    now: DateTime<Utc>,
) -> Result<(), Error> {
    let (index, windows): (Vec<_>, Vec<_>) = calls
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let w = window(c.started_at, c.employee_code.as_deref(), now, NEAR_MINUTES)?;
            Some((i, w))
        })
        .unzip();
    for Log(n, p) in logs(pg, tenant_id, windows).await? {
        let call = &mut calls[index[n]];
        let gap = |at: DateTime<Utc>| (at - call.started_at).abs();
        if call.position.as_ref().is_none_or(|q| gap(p.at) < gap(q.at)) {
            call.position = Some(Position {
                at: p.at,
                address: p.address,
                speed: p.speed,
                vehicle_name: p.vehicle_name,
            });
        }
    }
    Ok(())
}

/// 1 件の着信の前後の位置 (None = 着信が無い・消した)
pub async fn positions(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<Vec<Point>>, Error> {
    let caller: Option<(DateTime<Utc>, Option<String>)> = pg
        .tenant_tx(tenant_id, move |tx| {
            Box::pin(async move {
                let row = tx
                    .query_typed_opt(sql::CALLER, &[(&tenant_id, Type::UUID), (&id, Type::UUID)])
                    .await?;
                Ok(row.map(|r| (r.get(0), r.get(1))))
            })
        })
        .await?;
    let Some((started_at, code)) = caller else {
        return Ok(None);
    };
    let around = window(started_at, code.as_deref(), now, AROUND_MINUTES);
    let found = logs(pg, tenant_id, around.into_iter().collect()).await?;
    Ok(Some(found.into_iter().map(|Log(_, p)| p).collect()))
}

/// 自動の行を足す・埋める。この書き込みで番号が初めて入ったか (None = 別のテナントの id・手入力の行・消した行)
pub async fn upsert_auto(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    c: CallInput,
    dev: bool,
) -> Result<Option<bool>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_opt(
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
                .await?;
            Ok(row.map(|r| r.get(0)))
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

/// 書き直す。別の番号が入ったか (None = 行が無い)。自動の印 (`tenko_auto`) なら印だけを書き、書けなくても (人の印が在る・行が無い) 成功とする
pub async fn edit(
    pg: &mut PgClient,
    tenant_id: Uuid,
    id: Uuid,
    c: CallInput,
) -> Result<Option<bool>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            if c.tenko_auto {
                let kinds = c.tenko_kinds.unwrap_or_default();
                tx.execute_typed(
                    sql::SET_AUTO_KINDS,
                    &[
                        (&tenant_id, Type::UUID),
                        (&id, Type::UUID),
                        (&kinds, Type::TEXT_ARRAY),
                    ],
                )
                .await?;
                return Ok(Some(false));
            }
            let row = tx
                .query_typed_opt(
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
                        (&c.tenko_kinds, Type::TEXT_ARRAY),
                        (&c.sheet_date, Type::TEXT),
                        (&c.sheet_vehicle, Type::TEXT),
                    ],
                )
                .await?;
            Ok(row.map(|r| r.get(0)))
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
    // 連絡先の名前は 100 文字 (表の CHECK) で切る (1 件の長い名前で全部を落とさない)。DB に入らない文字は除く
    let names: Vec<Option<String>> = input
        .calls
        .iter()
        .map(|c| {
            tidy(c.contact_name.as_ref().map(|s| s.replace('\0', "")))
                .map(|s| s.chars().take(MAX_CONTACT_NAME).collect::<String>())
        })
        .collect();
    // 番号の形でないもの (携帯が入れてくる「非通知」等の文字) は番号なしとして残す
    let numbers: Vec<_> = input
        .calls
        .into_iter()
        .map(|c| tidy(c.caller_number).filter(|n| valid_number(n)))
        .collect();
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let added = tx
                .execute_typed(
                    sql::ADD_HISTORY,
                    &[
                        (&tenant_id, Type::UUID),
                        (&input.phone_mac, Type::TEXT),
                        (&at, Type::TIMESTAMPTZ_ARRAY),
                        (&numbers, Type::TEXT_ARRAY),
                        (&answered, Type::BOOL_ARRAY),
                        (&dev, Type::BOOL),
                        (&names, Type::TEXT_ARRAY),
                    ],
                )
                .await?;
            tx.execute_typed(
                sql::FILL_CONTACT_NAME,
                &[
                    (&tenant_id, Type::UUID),
                    (&input.phone_mac, Type::TEXT),
                    (&at, Type::TIMESTAMPTZ_ARRAY),
                    (&numbers, Type::TEXT_ARRAY),
                    (&names, Type::TEXT_ARRAY),
                ],
            )
            .await?;
            Ok(added)
        })
    })
    .await
}

async fn unlinked(pg: &mut PgClient, tenant_id: Uuid, all: bool) -> Result<Vec<String>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::UNLINKED,
                    &[(&tenant_id, Type::UUID), (&all, Type::BOOL)],
                )
                .await?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
    })
    .await
}

async fn settings_changed(pg: &mut PgClient, tenant_id: Uuid) -> Result<bool, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_one(sql::SETTINGS_CHANGED, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(row.get(0))
        })
    })
    .await
}

/// 番号と、その持ち主の LINE WORKS の userId (同じ順の 2 列)
type Pairs = (Vec<String>, Vec<String>);

/// 引いた番号と同じ順の、[`Call::lineworks_match`]
type Matches = Vec<Option<&'static str>>;

async fn set_matches(
    pg: &mut PgClient,
    tenant_id: Uuid,
    numbers: Vec<String>,
    matches: Matches,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::SET_MATCH,
                &[
                    (&tenant_id, Type::UUID),
                    (&numbers, Type::TEXT_ARRAY),
                    (&matches, Type::TEXT_ARRAY),
                ],
            )
            .await
        })
    })
    .await
}

async fn set_employees(
    pg: &mut PgClient,
    tenant_id: Uuid,
    (numbers, users): Pairs,
    all: bool,
) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::LINK,
                &[
                    (&tenant_id, Type::UUID),
                    (&numbers, Type::TEXT_ARRAY),
                    (&users, Type::TEXT_ARRAY),
                    (&all, Type::BOOL),
                ],
            )
            .await
        })
    })
    .await
}

pub(crate) async fn notice_recipients(
    pg: &mut PgClient,
    tenant_id: Uuid,
    group: &'static str,
) -> Result<Vec<String>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::NOTICE_RECIPIENTS,
                    &[(&tenant_id, Type::UUID), (&group, Type::TEXT)],
                )
                .await?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
    })
    .await
}

async fn claim_notice(
    pg: &mut PgClient,
    tenant_id: Uuid,
    numbers: Vec<String>,
    users: Vec<Option<String>>,
    matches: Matches,
) -> Result<Vec<Unnamed>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::CLAIM_NOTICE,
                    &[
                        (&tenant_id, Type::UUID),
                        (&numbers, Type::TEXT_ARRAY),
                        (&users, Type::TEXT_ARRAY),
                        (&matches, Type::TEXT_ARRAY),
                    ],
                )
                .await?;
            Ok(rows.iter().map(Unnamed::read).collect())
        })
    })
    .await
}

async fn release_notice(pg: &mut PgClient, tenant_id: Uuid, ids: Vec<Uuid>) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            tx.execute_typed(
                sql::RELEASE_NOTICE,
                &[(&tenant_id, Type::UUID), (&ids, Type::UUID_ARRAY)],
            )
            .await
        })
    })
    .await
}

/// 社員を引けなかった理由
enum LinkError {
    Db(Error),
    /// LINE WORKS の側の段の固定の語
    Lineworks(&'static str),
}

impl From<Error> for LinkError {
    fn from(e: Error) -> Self {
        Self::Db(e)
    }
}

impl From<&'static str> for LinkError {
    fn from(label: &'static str) -> Self {
        Self::Lineworks(label)
    }
}

/// 社員がまだ決まっていない着信の番号を LINE WORKS のメンバーと突き合わせ、社員を残す。失敗はログに残すだけ
/// (着信の記録は済んでいる)
async fn link(state: &AppState, tenant_id: Uuid) {
    let _ = logged_link(state, tenant_id, false).await;
}

/// 付いた・変わった行数。失敗はログに残して `None`
pub(crate) async fn logged_link(state: &AppState, tenant_id: Uuid, all: bool) -> Option<u64> {
    match try_link(state, tenant_id, all).await {
        Ok(n) => return Some(n),
        Err(LinkError::Db(e)) => {
            state.db_fail("phone call link", &e);
        }
        Err(LinkError::Lineworks(label)) => (state.log)(&format!(
            "tenko: phone call link failed: lineworks ({label})"
        )),
    }
    None
}

/// 問い合わせの間は DB の lock も transaction も持たない
async fn try_link(state: &AppState, tenant_id: Uuid, all: bool) -> Result<u64, LinkError> {
    let numbers = unlinked(&mut *state.pg.lock().await, tenant_id, all).await?;
    if numbers.is_empty() {
        return Ok(0);
    }
    let owners = ask_owners(state, tenant_id, numbers.clone()).await?;
    let matches: Matches = numbers.iter().map(|n| owners.lineworks_match(n)).collect();
    let owners: Pairs = owners
        .users
        .into_iter()
        .map(|o| (o.number, o.user_id))
        .unzip();
    let linked = set_employees(&mut *state.pg.lock().await, tenant_id, owners.clone(), all).await?;
    let saved = set_matches(
        &mut *state.pg.lock().await,
        tenant_id,
        numbers.clone(),
        matches.clone(),
    )
    .await;
    if let Err(e) = saved {
        state.db_fail("phone call lineworks match", &e);
    }
    if let Err(e) = notify_unlinked(state, tenant_id, numbers, owners, matches).await {
        state.db_fail("phone call notice", &e);
    }
    Ok(linked)
}

/// 引いた番号 (`numbers`) のうち社員と結び付かなかった着信を、まだなら知らせる。送る間は DB の lock も transaction も持たない
async fn notify_unlinked(
    state: &AppState,
    tenant_id: Uuid,
    numbers: Vec<String>,
    owners: Pairs,
    matches: Matches,
) -> Result<(), Error> {
    let to = notice_recipients(&mut *state.pg.lock().await, tenant_id, NOTICE_GROUP).await?;
    if to.is_empty() {
        return Ok(());
    }
    let mut owners: HashMap<_, _> = owners.0.into_iter().zip(owners.1).collect();
    let users = numbers.iter().map(|n| owners.remove(n)).collect();
    let calls = claim_notice(
        &mut *state.pg.lock().await,
        tenant_id,
        numbers,
        users,
        matches,
    )
    .await?;
    if calls.is_empty() {
        return Ok(());
    }
    let ids = calls.iter().map(|c| c.id).collect();
    let text = notice_text(calls);
    if !send_to_all(state, tenant_id, to, &text).await {
        release_notice(&mut *state.pg.lock().await, tenant_id, ids).await?;
    }
    Ok(())
}

/// 宛先の全員へ同じ本文を送る。1 人にでも届いたか (届かなかった宛先はログだけ)
pub(crate) async fn send_to_all(
    state: &AppState,
    tenant_id: Uuid,
    to: Vec<String>,
    text: &str,
) -> bool {
    let mut sent = false;
    for user_id in to {
        let body = json!({
            "to": { "user_id": user_id },
            "content": { "type": "text", "text": text },
        });
        let why = match ask(state, tenant_id, MESSAGES_PATH, body).await {
            Ok((200..=299, _)) => {
                sent = true;
                continue;
            }
            Ok(_) => "status",
            Err(label) => label,
        };
        (state.log)(&format!(
            "tenko: phone call notice failed: lineworks ({why})"
        ));
    }
    sent
}

/// 知らせの本文。着信ごとに 1 行 (新しい順、日本時間)。[`MAX_NOTICE_LINES`] を超えた着信は件数だけ。終わりに、名前の付け方の案内
pub fn notice_text(calls: Vec<Unnamed>) -> String {
    text_of("【名前の付かない着信】", calls)
}

/// 見出しを付けた [`notice_text`]。2 件以上をまとめた行には件数を出す
pub(crate) fn text_of(heading: &str, mut calls: Vec<Unnamed>) -> String {
    calls.sort_by_key(|c| Reverse(c.started_at));
    let mut text = format!("{heading}\n");
    for c in calls.iter().take(MAX_NOTICE_LINES) {
        // `2026-12-20 18:05` の月から後
        text.push_str(&jst_time(&c.started_at)[5..].replace('-', "/"));
        for part in c.phone.iter().chain([&c.number]) {
            text.push(' ');
            text.push_str(part);
        }
        if c.count > 1 {
            text.push_str(&format!(" {} 回", c.count));
        }
        text.push_str(match c.lineworks_match.as_deref() {
            Some("one") => " (LINE WORKS にあり・社員と未結び付け)\n",
            Some("many") => " (LINE WORKS で 2 人以上が同じ番号)\n",
            _ => " (LINE WORKS に無い番号)\n",
        });
    }
    if calls.len() > MAX_NOTICE_LINES {
        text.push_str(&format!("ほか {} 件\n", calls.len() - MAX_NOTICE_LINES));
    }
    let any = |found: &str| {
        calls
            .iter()
            .any(|c| c.lineworks_match.as_deref().unwrap_or("none") == found)
    };
    if any("one") {
        text.push_str("\n着信履歴の「社員と結び付ける」で社員を選ぶと、名前が付きます");
    }
    if any("many") {
        text.push_str("\nLINE WORKS の番号を 1 人だけに直すと、社員と結び付けられます");
    }
    if any("none") {
        text.push_str("\n着信履歴の「電話帳に登録」で名前を付けると、次から知らせません");
    }
    text
}

/// LINE WORKS の Worker へ渡す
async fn ask(
    state: &AppState,
    tenant_id: Uuid,
    path: &'static str,
    body: Value,
) -> Result<(u16, Vec<u8>), &'static str> {
    let lineworks = state.phone_owners.as_ref().ok_or("no binding")?;
    lineworks
        .post(tenant_id.to_string(), path, body.to_string())
        .await
}

pub(crate) async fn ask_owners(
    state: &AppState,
    tenant_id: Uuid,
    numbers: Vec<String>,
) -> Result<Owners, &'static str> {
    let body = json!({ "numbers": numbers });
    match ask(state, tenant_id, BY_PHONE_PATH, body).await? {
        (200, body) => serde_json::from_slice(&body).map_err(|_| "body"),
        _ => Err("status"),
    }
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
        .route("/tenko/phone-calls/{id}/positions", get(positions_handler))
        .route("/tenko/phone-calls/history", post(history_handler))
        .route("/tenko/phone-call-phones/{mac}", put(phone_handler))
}

/// 断る理由 (status と固定の語)
pub(crate) struct Reject(pub(crate) StatusCode, pub(crate) &'static str);

impl IntoResponse for Reject {
    fn into_response(self) -> Response {
        status_error(self.0, self.1)
    }
}

pub(crate) fn bad(word: &'static str) -> Reject {
    Reject(StatusCode::BAD_REQUEST, word)
}

/// 運行管理者席の鍵・admin のほか、ログインした運行管理者だけを通す。ほかは 403、DB に届かなければ 500。
/// ログインした運行管理者 = ログインの役割が manager か、LINE WORKS で結び付いた社員 (`users.lineworks_id` →
/// `bp_notify_settings` → `employees`) の役割に manager / admin を含む人 (点呼簿 ippoan の rust-tenko-book-worker と同じ判定)。
/// 席の鍵の無い PC で自分のログイン (役割は viewer) で開いた運行管理者も着信を見られるように (ippoan/alc-app の 2026-12-21 の不具合報告)
pub(crate) async fn guard(
    state: &AppState,
    tenant_id: Uuid,
    dev: &DeviceDevSlot,
    user: &Option<Extension<AuthUser>>,
) -> Result<(), Reject> {
    if dev.is_tenko_manager() || is_admin(user) {
        return Ok(());
    }
    let Some(Extension(u)) = user else {
        return Err(Reject(StatusCode::FORBIDDEN, "forbidden"));
    };
    if u.role == "manager" {
        return Ok(());
    }
    let user_id = u.user_id;
    let linked = state
        .pg
        .lock()
        .await
        .tenant_tx(tenant_id, move |tx| {
            Box::pin(async move {
                let row = tx
                    .query_typed_one(
                        sql::LINKED_MANAGER,
                        &[(&tenant_id, Type::UUID), (&user_id, Type::UUID)],
                    )
                    .await?;
                Ok(row.get::<_, bool>(0))
            })
        })
        .await;
    match linked {
        Ok(true) => Ok(()),
        Ok(false) => Err(Reject(StatusCode::FORBIDDEN, "forbidden")),
        Err(e) => Err(Reject(state.db_fail("manager check", &e), "internal_error")),
    }
}

/// キオスクの鍵の role (auth-worker の端末 JWT の claim と同じ値)
const DEVICE_ROLE_KIOSK: &str = "device-kiosk";

/// 自動の書き込みの口だけの判定: [`guard`] に加えて、キオスクの鍵 (role がちょうど 1 つで完全一致) も通す
async fn record_guard(
    state: &AppState,
    tenant_id: Uuid,
    dev: &DeviceDevSlot,
    user: &User,
    headers: &HeaderMap,
) -> Result<(), Reject> {
    let mut roles = headers.get_all(DEVICE_ROLE_HEADER).iter();
    match (roles.next(), roles.next()) {
        (Some(role), None) if role == DEVICE_ROLE_KIOSK => Ok(()),
        _ => guard(state, tenant_id, dev, user).await,
    }
}

fn body(input: Result<Json<CallInput>, JsonRejection>) -> Result<CallInput, Reject> {
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    check(input).map_err(bad)
}

pub(crate) fn path_id(id: Result<Path<Uuid>, PathRejection>) -> Result<Uuid, Reject> {
    id.map(|Path(id)| id)
        .map_err(|_| Reject(StatusCode::NOT_FOUND, "not_found"))
}

pub(crate) fn now(state: &AppState) -> DateTime<Utc> {
    DateTime::from_timestamp_millis((state.clock)()).unwrap_or_default()
}

/// 書いた行数の応答 (0 行なら 404)
pub(crate) fn written(state: &AppState, stage: &'static str, got: Result<u64, Error>) -> Response {
    match got {
        Ok(0) => StatusCode::NOT_FOUND.into_response(),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => state.db_fail(stage, &e).into_response(),
    }
}

/// 書いた結果の応答 (行が無ければ 404)。新しい番号が入ったら社員を引く
async fn written_call(
    state: &AppState,
    tenant_id: Uuid,
    stage: &'static str,
    got: Result<Option<bool>, Error>,
) -> Response {
    if let Ok(Some(true)) = got {
        link(state, tenant_id).await;
    }
    written(state, stage, got.map(|row| row.map_or(0, |_| 1)))
}

pub(crate) type User = Option<Extension<AuthUser>>;
type CallBody = Result<Json<CallInput>, JsonRejection>;
pub(crate) type IdPath = Result<Path<Uuid>, PathRejection>;

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    filter: Result<Query<CallFilter>, QueryRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let Query(filter) = filter.map_err(|_| bad("invalid_query"))?;
    let limit = filter.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(bad("invalid_limit"));
    }
    let mut pg = state.pg.lock().await;
    let mut got = match list(&mut pg, tenant_id, filter, limit).await {
        Ok(l) => l,
        Err(e) => return Ok(state.db_fail("phone call list", &e).into_response()),
    };
    if let Err(e) = add_positions(&mut pg, tenant_id, &mut got.calls, now(&state)).await {
        state.db_fail("phone call position", &e);
    }
    match logs_updated(&mut pg, tenant_id).await {
        Ok(at) => got.dtako_updated_at = at,
        Err(e) => {
            state.db_fail("phone call dtako updated", &e);
        }
    }
    Ok(Json(got).into_response())
}

async fn positions_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let id = path_id(id)?;
    let got = positions(&mut *state.pg.lock().await, tenant_id, id, now(&state)).await;
    Ok(match got {
        Ok(Some(points)) => Json(json!({ "points": points })).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => state.db_fail("phone call positions", &e).into_response(),
    })
}

async fn create_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    input: CallBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let input = body(input)?;
    let has_number = input.caller_number.is_some();
    let got = insert_manual(&mut *state.pg.lock().await, tenant_id, input, dev.get()).await;
    Ok(match got {
        Ok(id) => {
            if has_number {
                link(&state, tenant_id).await;
            }
            (StatusCode::CREATED, Json(json!({ "id": id }))).into_response()
        }
        Err(e) => state.db_fail("phone call create", &e).into_response(),
    })
}

async fn auto_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    id: IdPath,
    input: CallBody,
) -> Result<Response, Reject> {
    record_guard(&state, tenant_id, &dev, &user, &headers).await?;
    let (id, input) = (path_id(id)?, body(input)?);
    if input.phone_mac.is_none() {
        return Err(bad("invalid_phone"));
    }
    let got = upsert_auto(&mut *state.pg.lock().await, tenant_id, id, input, dev.get()).await;
    Ok(written_call(&state, tenant_id, "phone call record", got).await)
}

async fn edit_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    id: IdPath,
    input: CallBody,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    let (id, input) = (path_id(id)?, body(input)?);
    let got = edit(&mut *state.pg.lock().await, tenant_id, id, input).await;
    Ok(written_call(&state, tenant_id, "phone call edit", got).await)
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
    let mut pg = state.pg.lock().await;
    let got = delete(&mut pg, tenant_id, id).await;
    Ok(written(&state, "phone call delete", got))
}

async fn history_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    headers: HeaderMap,
    input: Result<Json<HistoryInput>, JsonRejection>,
) -> Result<Response, Reject> {
    record_guard(&state, tenant_id, &dev, &user, &headers).await?;
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    if input.relink {
        guard(&state, tenant_id, &dev, &user).await?;
        return match logged_link(&state, tenant_id, true).await {
            Some(n) => Ok(Json(json!({ "added": 0, "linked": n })).into_response()),
            None => Err(Reject(StatusCode::BAD_GATEWAY, "lineworks_unavailable")),
        };
    }
    if !valid_mac(&input.phone_mac) {
        return Err(bad("invalid_phone"));
    }
    if input.calls.len() > MAX_HISTORY {
        return Err(bad("invalid_limit"));
    }
    let got = add_history(&mut *state.pg.lock().await, tenant_id, input, dev.get()).await;
    Ok(match got {
        Ok(n) => {
            // 着信が増えなくても、管理画面で社員を結び付けた直後なら引き直す (確かめられなければ今回は見送る)
            if n > 0
                || settings_changed(&mut *state.pg.lock().await, tenant_id)
                    .await
                    .unwrap_or(false)
            {
                link(&state, tenant_id).await;
            }
            Json(json!({ "added": n })).into_response()
        }
        Err(e) => state.db_fail("phone call history", &e).into_response(),
    })
}

async fn phone_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    user: User,
    Path(mac): Path<String>,
    input: Result<Json<PhoneInput>, JsonRejection>,
) -> Result<Response, Reject> {
    guard(&state, tenant_id, &dev, &user).await?;
    if !valid_mac(&mac) {
        return Err(bad("invalid_phone"));
    }
    let Json(input) = input.map_err(|_| bad("invalid_body"))?;
    let name = tidy(Some(input.name));
    if name.as_deref().is_some_and(|n| too_long(n, 100)) {
        return Err(bad("invalid_text"));
    }
    let mut pg = state.pg.lock().await;
    // 無い名前を消すのも成功とする
    let got = set_phone(&mut pg, tenant_id, mac, name).await;
    Ok(written(&state, "phone name", got.map(|n| n.max(1))))
}
