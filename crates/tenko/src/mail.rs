//! 点呼の異常のメール (Refs ippoan/alc-app#676)。自動点呼機器の認定要件 (日常点検の NG・安全の判定による中断・
//! 点呼の遅延を運行管理者へ知らせる) に合わせ、webhook を設定していない事業者にも、テナントの notify のグループ
//! **「点呼の異常」** のメンバーへ 1 人 1 通のメールを送る。手本は ippoan/alc-measurements-worker の
//! アルコール検知メール (`crates/measurements/src/alert.rs`)。宛先は notify の既存の表 (`notify_groups`・
//! `notify_recipient_groups`・`notify_recipients`) から引き、専用の表は作らない。
//!
//! 送る種類は 11 ([`compose`] が件名・本文を組めるもの。ほかの種類は送らない):
//! - `tenko_interrupted` (中断)・`inspection_ng` (日常点検の NG) — 測定の口が [`crate::fire`] に渡し、口が
//!   tenant の一致と dev端末の除外を通して [`crate::deliver::Outbox`] に積んだ控え。worker が応答の後に
//!   [`notify_all`] で送る (webhook の送信と同じ控え。dev端末の要求・テナントの違う payload は積まれないので送らない)
//! - `tenko_overdue` (遅延) — [`crate::overdue::run`] が通知済みの印を先に付けた予定だけ (同じ予定に 2 回送らない)
//! - `it_tenko_pending` (IT点呼 の着信 = 運行管理者の判定待ち。Refs ippoan/alc-app-s3#352) — 測定の口が判定待ちの IT点呼 を
//!   新しく作ったときに [`crate::fire`] へ渡す (1 件 1 回)。**メールだけ** ([`MAIL_ONLY`]。webhook の種類には無い)
//! - `remote_tenko_pending` (遠隔点呼 の着信 = 遠隔点呼が運行管理者の判定待ちになった)・`tenko_judged` (IT点呼・遠隔点呼 の
//!   運行管理者の判定。OK でも NG でも、可否と理由まで) — 測定の口が [`crate::fire`] へ渡す。**メールだけ** ([`MAIL_ONLY`])
//! - `tenko_escalated` (遠隔点呼への切り替え。自動点呼で血圧・体温が平時の値の許容幅を外れたとき。認定要件 11
//!   「安全な運転ができないおそれ → 直ちに運行管理者へ通知」) — 測定の口が切り替えたときに [`crate::fire`] へ渡す。
//!   **メールだけ** ([`MAIL_ONLY`]。webhook の種類には無い)
//!
//! - `tenko_completed` (点呼の完了。全区分)・`tenko_cancelled` (取消)・`safety_judgment_fail` (安全運転の判定の不合格)・
//!   `equipment_failure` (機器故障) — 測定の口が [`crate::fire`] へ渡すもの、止まった点呼の自動取消 ([`crate::stale::run`]) と
//!   管理画面からの故障の記録 ([`crate::failures`]) が積むもの。webhook も送る
//!
//! 同じ出来事でメールを 1 通にするため、payload の一番外の `mail` が false の控えはメールを送らない ([`mail_wanted`]。
//! webhook は送り、本文からその鍵を外す = [`crate::deliver::webhook_payload`])。
//!
//! 宛先のグループは種類で分ける ([`route`]。[`notify`] は [`GROUPS`] の 4 つを順に回る): IT点呼・遠隔点呼 の着信と判定
//! ([`NOTICE_KINDS`]) は **「IT点呼通知」** ([`NOTICE_GROUP`]、件名は「【IT点呼通知】」)、点呼の完了は「通常点呼通知」、
//! 機器故障は「機器故障」、ほか (取消・安全運転の判定の不合格を含む) は「点呼の異常」。毎朝の判定待ちのまとめ
//! ([`crate::it_pending`]) も「IT点呼通知」へ [`send_to_group`] で送る。どのグループもテナントに無ければ送らない。
//!
//! 送るのは [`Mailer`] (worker では Cloudflare の `send_email` の binding、テストでは偽物)。無ければ (`None`) 送らない。
//! 失敗はログ 1 行だけで、リトライしない。**ログは固定の語だけ** (メールアドレス・tenant_id・氏名を出さない)。

use std::sync::Arc;

use alc_worker_db::{kind, PgClient, TxOutput};
use chrono::{DateTime, FixedOffset};
use futures_util::future::BoxFuture;
use futures_util::lock::Mutex;
use serde_json::Value;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::deliver::Event;
use crate::LogSink;

/// 宛先のグループの名前 (テナントごとに notify の画面で作る。`notify_groups` は (tenant_id, name) が UNIQUE)
pub const GROUP: &str = "点呼の異常";

/// 件名の接頭辞
pub const SUBJECT_PREFIX: &str = "【点呼の異常】";

/// IT点呼・遠隔点呼 の知らせ (異常ではないもの = 着信・判定と判定待ちのまとめ) の宛先のグループの名前。テナントごとに
/// notify の画面で作る (空で始まる。宛先を入れるまで誰にも届かない)
pub const NOTICE_GROUP: &str = "IT点呼通知";

/// IT点呼・遠隔点呼 の知らせの件名の接頭辞
pub const NOTICE_SUBJECT_PREFIX: &str = "【IT点呼通知】";

/// 点呼の完了 (全区分) の宛先のグループの名前
pub const NORMAL_GROUP: &str = "通常点呼通知";

/// 点呼の完了の件名の接頭辞
pub const NORMAL_SUBJECT_PREFIX: &str = "【通常点呼通知】";

/// 機器故障の宛先のグループの名前
pub const FAILURE_GROUP: &str = "機器故障";

/// 機器故障の件名の接頭辞
pub const FAILURE_SUBJECT_PREFIX: &str = "【機器故障】";

/// 宛先のグループと件名の接頭辞の全部 ([`notify`] はこの順で送る)
pub const GROUPS: [(&str, &str); 4] = [
    (GROUP, SUBJECT_PREFIX),
    (NOTICE_GROUP, NOTICE_SUBJECT_PREFIX),
    (NORMAL_GROUP, NORMAL_SUBJECT_PREFIX),
    (FAILURE_GROUP, FAILURE_SUBJECT_PREFIX),
];

/// 値が引けないときの表示
pub const UNKNOWN: &str = "不明";

/// IT点呼 の着信 (判定待ちの IT点呼 ができた) の種類
pub const IT_TENKO_PENDING: &str = "it_tenko_pending";

/// 遠隔点呼への切り替え (血圧・体温が平時の値の許容幅を外れた) の種類
pub const TENKO_ESCALATED: &str = "tenko_escalated";

/// 遠隔点呼 の着信 (遠隔点呼が運行管理者の判定待ちになった) の種類
pub const REMOTE_TENKO_PENDING: &str = "remote_tenko_pending";

/// IT点呼・遠隔点呼 の運行管理者の判定 (OK でも NG でも) の種類
pub const TENKO_JUDGED: &str = "tenko_judged";

/// 点呼の完了 (自動・遠隔・IT・通常の全区分) の種類
pub const TENKO_COMPLETED: &str = "tenko_completed";

/// 点呼の取消 (乗務員・運行管理者の取消、アルコール検知・日常点検の NG による中止、止まった点呼の自動取消) の種類
pub const TENKO_CANCELLED: &str = "tenko_cancelled";

/// 安全運転の判定 (体温・血圧・自己申告) の不合格の種類
pub const SAFETY_JUDGMENT_FAIL: &str = "safety_judgment_fail";

/// 機器故障の記録 (キオスクからの自動の記録・管理画面からの手動の記録) の種類
pub const EQUIPMENT_FAILURE: &str = "equipment_failure";

/// メールだけで知らせる種類 (webhook の設定の種類 (`webhook_configs.event_type` の CHECK) に無いので、webhook の送信
/// ([`crate::deliver::deliver_all`]) は飛ばす)
pub const MAIL_ONLY: [&str; 4] = [
    IT_TENKO_PENDING,
    TENKO_ESCALATED,
    REMOTE_TENKO_PENDING,
    TENKO_JUDGED,
];

/// 「IT点呼通知」へ送る種類 (IT点呼・遠隔点呼 の知らせ)
pub const NOTICE_KINDS: [&str; 3] = [IT_TENKO_PENDING, REMOTE_TENKO_PENDING, TENKO_JUDGED];

/// 遠隔点呼への切り替えのメールに載せる値 (表示, 測った値の鍵, 平時の値の鍵, 単位)。この順で並べる
pub const ESCALATED_VALUES: [(&str, &str, &str, &str); 3] = [
    ("最高血圧", "systolic", "baseline_systolic", " mmHg"),
    ("最低血圧", "diastolic", "baseline_diastolic", " mmHg"),
    ("体温", "temperature", "baseline_temperature", " ℃"),
];

/// 種類ごとの (宛先のグループ, 件名の接頭辞)。点呼の完了は「通常点呼通知」、機器故障は「機器故障」、
/// [`NOTICE_KINDS`] は「IT点呼通知」、ほか (取消・安全運転の判定の不合格を含む) は「点呼の異常」
pub fn route(kind: &str) -> (&'static str, &'static str) {
    if kind == TENKO_COMPLETED {
        (NORMAL_GROUP, NORMAL_SUBJECT_PREFIX)
    } else if kind == EQUIPMENT_FAILURE {
        (FAILURE_GROUP, FAILURE_SUBJECT_PREFIX)
    } else if NOTICE_KINDS.contains(&kind) {
        (NOTICE_GROUP, NOTICE_SUBJECT_PREFIX)
    } else {
        (GROUP, SUBJECT_PREFIX)
    }
}

/// payload の一番外の `mail` が false の控えはメールを送らない (同じ出来事のメールは別の種類で 1 通だけ送るため。
/// webhook は送る)。鍵が無い・false 以外なら送る
pub fn mail_wanted(event: &Event) -> bool {
    event.payload.get("mail") != Some(&Value::Bool(false))
}

/// 送信の段の失敗。持つのは段の名前だけ (宛先・本文・ランタイムのエラー文を持たない)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailError(pub &'static str);

/// 1 人宛の 1 通 (差出人は送り手 [`Mailer`] が持つ)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub body: String,
}

/// メールの送り手 (worker では `send_email` の binding、テストでは偽物)
pub trait Mailer: Send + Sync {
    fn send<'a>(&'a self, mail: &'a Mail) -> BoxFuture<'a, Result<(), MailError>>;
}

pub type SharedMailer = Arc<dyn Mailer>;

pub mod sql {
    /// 宛先 (alc-measurements-worker の alert.rs の `RECIPIENTS` の写し)。グループ → (LEFT JOIN) メンバー → 宛先。
    /// グループが在ってメンバーが 0 でもグループの行は 1 行返る (email は NULL)。グループが無ければ 0 行 —
    /// 設定漏れと「メンバー 0」を見分けるため。使えない宛先 (`enabled` でない・email が NULL) は JOIN の条件で落とす。
    /// $1 グループの名前 / $2 tenant_id → email
    pub const RECIPIENTS: &str = "SELECT r.email \
         FROM alc_api.notify_groups g \
         LEFT JOIN alc_api.notify_recipient_groups m ON m.group_id = g.id \
         LEFT JOIN alc_api.notify_recipients r ON r.id = m.recipient_id \
             AND r.tenant_id = $2 AND r.enabled AND r.email IS NOT NULL \
         WHERE g.name = $1 AND g.tenant_id = $2";
}

/// グループの宛先 (グループが在るか, 使える email (昇順・重複なし))
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipients {
    pub group_exists: bool,
    pub emails: Vec<String>,
}

impl TxOutput for Recipients {}

/// グループ (`group`。[`GROUPS`] のどれか) の使える宛先を、短い tenant_tx 1 回で引く (dev の軸は持たない表)
pub async fn recipients(
    pg: &mut PgClient,
    tenant_id: Uuid,
    group: &'static str,
) -> Result<Recipients, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::RECIPIENTS,
                    &[(&group, Type::TEXT), (&tenant_id, Type::UUID)],
                )
                .await?;
            let mut emails: Vec<String> = rows
                .iter()
                .filter_map(|r| r.get::<_, Option<String>>(0))
                .filter(|e| !e.trim().is_empty())
                .collect();
            // 同じ email の宛先が 2 つ在っても 1 通
            emails.sort();
            emails.dedup();
            Ok(Recipients {
                group_exists: !rows.is_empty(),
                emails,
            })
        })
    })
    .await
}

/// 改行を空白にした 1 行の文字列 (件名・本文の行を崩させない)
fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// `data` の文字列の項目 (無い・空なら None)
fn text<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    data.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// 時刻を日本時間の `YYYY-MM-DD HH:MM` に
pub fn jst_time<Tz: chrono::TimeZone>(t: &DateTime<Tz>) -> String {
    let jst = FixedOffset::east_opt(9 * 3600).expect("+09:00");
    t.with_timezone(&jst).format("%Y-%m-%d %H:%M").to_string()
}

/// RFC 3339 の時刻を日本時間の `YYYY-MM-DD HH:MM` に (読めなければ [`UNKNOWN`])
fn jst(at: Option<&str>) -> String {
    at.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| jst_time(&t))
        .unwrap_or_else(|| UNKNOWN.to_owned())
}

/// 1 行にした文字列 (無い・空なら [`UNKNOWN`])
pub fn or_unknown(value: Option<&str>) -> String {
    value
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| UNKNOWN.to_owned(), one_line)
}

/// 機器故障の「内容」。改行を残し、2 行以上なら「内容:」の次の行から頭に全角の空白を付けて並べる
/// (入力された文の「機器: …」の行を、本文のほかの行と取り違えないように)。
/// 先頭と末尾の空行は落とし、続く空行は 1 つにまとめる。無い・空なら [`UNKNOWN`]
fn description_lines(value: Option<&str>) -> String {
    let unified = value.unwrap_or_default().replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    for line in unified.split(['\r', '\n']) {
        if !line.trim().is_empty() {
            lines.push(line);
        } else if lines.last().is_some_and(|l| !l.is_empty()) {
            lines.push("");
        }
    }
    // 空行は続けて入らないので、末尾に残るのは多くて 1 つ
    if lines.last() == Some(&"") {
        lines.pop();
    }
    match lines[..] {
        [] => format!("内容: {UNKNOWN}"),
        [line] => format!("内容: {line}"),
        _ => lines.iter().fold("内容:".to_owned(), |out, line| {
            let indent = if line.is_empty() { "" } else { "\u{3000}" };
            out + "\n" + indent + line
        }),
    }
}

/// 点呼の種類の表示 (値そのもの。無い・空なら [`UNKNOWN`])
pub fn tenko_type_label(value: Option<&str>) -> String {
    match value.filter(|s| !s.trim().is_empty()) {
        Some("pre_operation") => "乗務前".to_owned(),
        Some("post_operation") => "乗務後".to_owned(),
        Some("normal") => "通常".to_owned(),
        Some(other) => one_line(other),
        None => UNKNOWN.to_owned(),
    }
}

/// 点呼の種類の表示 (`data` の `tenko_type`)
fn tenko_type(data: &Value) -> String {
    tenko_type_label(text(data, "tenko_type"))
}

/// 安全の判定で外れた項目の表示 (測定の口の `failed_items` の語)
fn failed_item(item: &str) -> String {
    match item {
        "illness" => "疾病".to_owned(),
        "fatigue" => "疲労".to_owned(),
        "sleep_deprivation" => "睡眠不足".to_owned(),
        "temperature" => "体温".to_owned(),
        "systolic" => "最高血圧".to_owned(),
        "diastolic" => "最低血圧".to_owned(),
        other => one_line(other),
    }
}

/// 安全の判定で外れた項目の表示の並び (`data` の `failed_items`。無ければ空)
fn failed_items(data: &Value) -> Vec<String> {
    data.get("failed_items")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(failed_item)
                .collect()
        })
        .unwrap_or_default()
}

/// 機器故障の種類の表示 ([`crate::failures::FAILURE_TYPES`] の語。ほかは値そのもの、無ければ [`UNKNOWN`])
fn failure_type_label(value: Option<&str>) -> String {
    match value {
        Some("face_recognition_error") => "顔認証のエラー".to_owned(),
        Some("measurement_recording_failed") => "測定の記録の失敗".to_owned(),
        Some("kiosk_offline") => "キオスクのオフライン".to_owned(),
        Some("database_sync_error") => "データベースの同期のエラー".to_owned(),
        Some("webhook_delivery_failed") => "Webhook の送信の失敗".to_owned(),
        Some("session_state_error") => "点呼のセッションの状態のエラー".to_owned(),
        Some("photo_storage_error") => "写真の保存のエラー".to_owned(),
        Some("printer_error") => "印刷のエラー".to_owned(),
        Some("manual_report") => "手動の報告".to_owned(),
        other => or_unknown(other),
    }
}

/// 運行管理者の判定の表示 (`ok` = 従事できる / `ng` = 従事できない。ほかは値そのもの、無ければ [`UNKNOWN`])
fn judgment_label(value: Option<&str>) -> String {
    match value {
        Some("ok") => "従事できる".to_owned(),
        Some("ng") => "従事できない".to_owned(),
        other => or_unknown(other),
    }
}

/// 日常点検の項目 (測定の口の `inspection` の鍵) と表示。この順で並べる
pub const INSPECTION_ITEMS: [(&str, &str); 8] = [
    ("brakes", "ブレーキ"),
    ("tires", "タイヤ"),
    ("lights", "灯火類"),
    ("steering", "ハンドル"),
    ("wipers", "ワイパー"),
    ("mirrors", "ミラー"),
    ("horn", "警音器"),
    ("seatbelts", "シートベルト"),
];

/// 本文の末尾
pub const FOOTER: &str = "\nこのメールは自動点呼の記録から送っています。\n";

/// 種類ごとの件名と本文 (日本語。時刻は日本時間)。メールを送らない種類は None。
/// payload は webhook と同じもの (`timestamp` と `data`)
pub fn compose(event: &Event) -> Option<(String, String)> {
    let p = &event.payload;
    let data = p.get("data").unwrap_or(&Value::Null);
    let name = text(data, "employee_name").map_or_else(|| UNKNOWN.to_owned(), one_line);
    let mut lines = vec![];
    let title: String = match event.event_type {
        "tenko_interrupted" => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "日時: {} (日本時間)",
                jst(p.get("timestamp").and_then(Value::as_str))
            ));
            if let Some(reason) = text(data, "reason") {
                lines.push(format!("理由: {}", one_line(reason)));
            }
            let failed = failed_items(data);
            if !failed.is_empty() {
                lines.push(format!("安全の判定で外れた項目: {}", failed.join("、")));
            }
            "点呼が中断されました".to_owned()
        }
        "inspection_ng" => {
            let inspection = data.get("inspection").unwrap_or(&Value::Null);
            let at = inspection
                .get("inspected_at")
                .and_then(Value::as_str)
                .or_else(|| p.get("timestamp").and_then(Value::as_str));
            let ng: Vec<&str> = INSPECTION_ITEMS
                .iter()
                .filter(|(key, _)| inspection.get(key).and_then(Value::as_str) == Some("ng"))
                .map(|(_, label)| *label)
                .collect();
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("日時: {} (日本時間)", jst(at)));
            if !ng.is_empty() {
                lines.push(format!("NG の項目: {}", ng.join("、")));
            }
            lines.push("点呼は中止しました。".to_owned());
            "日常点検で NG がありました".to_owned()
        }
        "tenko_overdue" => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "予定の時刻: {} (日本時間)",
                jst(data.get("scheduled_at").and_then(Value::as_str))
            ));
            if let Some(m) = data.get("minutes_overdue").and_then(Value::as_i64) {
                lines.push(format!("超過: {m} 分"));
            }
            let state = if data.get("session_id").is_some_and(|v| !v.is_null()) {
                "開始したが完了していない"
            } else {
                "開始していない"
            };
            lines.push(format!("点呼の状態: {state}"));
            "点呼が予定の時刻を過ぎても完了していません".to_owned()
        }
        IT_TENKO_PENDING | REMOTE_TENKO_PENDING => {
            let (method, todo) = if event.event_type == IT_TENKO_PENDING {
                ("IT点呼", "IT点呼 の画面で応答し、判定を保存してください。")
            } else {
                ("遠隔点呼", "遠隔点呼 の画面で判定を保存してください。")
            };
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "開始: {} (日本時間)",
                jst(text(data, "started_at").or_else(|| text(p, "timestamp")))
            ));
            lines.push(format!("拠点: {}", or_unknown(text(data, "location"))));
            lines.push(todo.to_owned());
            format!("{method} の着信がありました (運行管理者の判定待ち)")
        }
        TENKO_JUDGED => {
            let method = text(data, "tenko_method").map(one_line);
            let verdict = judgment_label(text(data, "judgment"));
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            if let Some(m) = &method {
                lines.push(format!("点呼の方法: {m}"));
            }
            lines.push(format!("判定: {verdict}"));
            lines.push(format!(
                "判定した運行管理者: {}",
                or_unknown(text(data, "judged_by_name"))
            ));
            lines.push(format!(
                "判定の時刻: {} (日本時間)",
                jst(p.get("timestamp").and_then(Value::as_str))
            ));
            if let Some(how) = text(data, "judgment_method") {
                let how = match how {
                    "it" => "IT点呼".to_owned(),
                    "in_person" => "対面".to_owned(),
                    other => one_line(other),
                };
                lines.push(format!("確認の方法: {how}"));
            }
            if let Some(reason) = text(data, "reason") {
                lines.push(format!("理由: {}", one_line(reason)));
            }
            if let Some(measure) = text(data, "alternative_measure") {
                lines.push(format!("代替措置: {}", one_line(measure)));
            }
            format!("{} の判定: {verdict}", method.as_deref().unwrap_or("点呼"))
        }
        TENKO_ESCALATED => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "日時: {} (日本時間)",
                jst(p.get("timestamp").and_then(Value::as_str))
            ));
            if let Some(reason) = text(data, "reason") {
                lines.push(format!("理由: {}", one_line(reason)));
            }
            // 測った値が無い項目は行ごと出さない。平時の値が無ければ測った値だけ
            let number = |key: &str| data.get(key).filter(|v| v.is_number());
            for (label, key, baseline, unit) in ESCALATED_VALUES {
                if let Some(v) = number(key) {
                    let base = number(baseline)
                        .map(|b| format!(" (平時の値: {b}{unit})"))
                        .unwrap_or_default();
                    lines.push(format!("{label}: {v}{unit}{base}"));
                }
            }
            "遠隔点呼に切り替えました".to_owned()
        }
        TENKO_COMPLETED => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            if let Some(m) = text(data, "tenko_method") {
                lines.push(format!("点呼の方法: {}", one_line(m)));
            }
            lines.push(format!(
                "完了: {} (日本時間)",
                jst(text(data, "completed_at").or_else(|| text(p, "timestamp")))
            ));
            "点呼が完了しました".to_owned()
        }
        TENKO_CANCELLED => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "日時: {} (日本時間)",
                jst(p.get("timestamp").and_then(Value::as_str))
            ));
            if let Some(reason) = text(data, "cancel_reason") {
                lines.push(format!("取消の理由: {}", one_line(reason)));
            }
            "点呼が取り消されました".to_owned()
        }
        SAFETY_JUDGMENT_FAIL => {
            lines.push(format!("乗務員: {name}"));
            lines.push(format!("点呼の種類: {}", tenko_type(data)));
            lines.push(format!(
                "日時: {} (日本時間)",
                jst(p.get("timestamp").and_then(Value::as_str))
            ));
            let failed = failed_items(data);
            if !failed.is_empty() {
                lines.push(format!("外れた項目: {}", failed.join("、")));
            }
            "安全運転の判定が不合格になりました".to_owned()
        }
        EQUIPMENT_FAILURE => {
            lines.push(format!(
                "故障の種類: {}",
                failure_type_label(text(data, "failure_type"))
            ));
            lines.push(description_lines(text(data, "description")));
            if let Some(device) = text(data, "device_name") {
                lines.push(format!("機器: {}", one_line(device)));
            }
            lines.push(format!(
                "検出: {} (日本時間)",
                jst(text(data, "detected_at").or_else(|| text(p, "timestamp")))
            ));
            // 点呼に結び付く故障だけ乗務員を載せる (結び付かなければ名前は null)
            if let Some(driver) = text(data, "employee_name") {
                lines.push(format!("乗務員: {}", one_line(driver)));
            }
            "機器故障を記録しました".to_owned()
        }
        _ => return None,
    };
    if let Some(manager) = text(data, "responsible_manager_name") {
        lines.push(format!("運行管理者: {}", one_line(manager)));
    }
    let body = format!("{title}。\n\n{}\n{FOOTER}", lines.join("\n"));
    let (_, prefix) = route(event.event_type);
    Some((format!("{prefix}{title}"), body))
}

/// テナントの控えのうち [`compose`] が組めるものを、種類ごとのグループ ([`route`]) の宛先へ 1 人 1 通ずつ送る。
/// 組めるものが無ければ DB に触らない。宛先はグループごとに 1 回だけ引く (pg の lock は引く間だけ持つ)。
/// 送らない理由・失敗はログ 1 行 (固定の語。グループが無いときだけ別の語 = 設定漏れの見分け)。返すのは (送れた数, 失敗した数)
pub async fn notify(
    pg: &Arc<Mutex<PgClient>>,
    mailer: Option<&SharedMailer>,
    log: &LogSink,
    tenant_id: Uuid,
    events: &[Event],
) -> (usize, usize) {
    let (mut sent, mut failed) = (0, 0);
    for (group, _) in GROUPS {
        let mails: Vec<(String, String)> = events
            .iter()
            .filter(|e| mail_wanted(e) && route(e.event_type).0 == group)
            .filter_map(compose)
            .collect();
        let (s, f) = send_to_group(pg, mailer, log, tenant_id, group, &mails).await;
        sent += s;
        failed += f;
    }
    (sent, failed)
}

/// 組んだ (件名, 本文) を、テナントのグループ `group` の宛先へ 1 人 1 通ずつ送る。無ければ DB に触らない。
/// 宛先は 1 回だけ引く (pg の lock は引く間だけ持つ)。送らない理由・失敗はログ 1 行 (固定の語。グループが無いときだけ
/// 別の語 = 設定漏れの見分け)。返すのは (送れた数, 失敗した数)
pub async fn send_to_group(
    pg: &Arc<Mutex<PgClient>>,
    mailer: Option<&SharedMailer>,
    log: &LogSink,
    tenant_id: Uuid,
    group: &'static str,
    mails: &[(String, String)],
) -> (usize, usize) {
    if mails.is_empty() {
        return (0, 0);
    }
    let Some(mailer) = mailer else {
        log("tenko: anomaly mail skipped: no mailer");
        return (0, 0);
    };
    let found = {
        let mut c = pg.lock().await;
        recipients(&mut c, tenant_id, group).await
    };
    let to = match found {
        Ok(r) if !r.group_exists => {
            log("tenko: anomaly mail skipped: no group");
            return (0, 0);
        }
        Ok(r) if r.emails.is_empty() => {
            log("tenko: anomaly mail skipped: no recipients");
            return (0, 0);
        }
        Ok(r) => r.emails,
        Err(e) => {
            log(&format!("tenko: anomaly mail failed: db ({})", kind(&e)));
            return (0, 0);
        }
    };
    let (mut sent, mut failed) = (0, 0);
    for (subject, body) in mails {
        for addr in &to {
            let mail = Mail {
                to: addr.clone(),
                subject: subject.clone(),
                body: body.clone(),
            };
            match mailer.send(&mail).await {
                Ok(()) => sent += 1,
                Err(e) => {
                    failed += 1;
                    log(&format!("tenko: anomaly mail send failed: {}", e.0));
                }
            }
        }
    }
    (sent, failed)
}

/// 口が積んだ控え (応答の後) を、テナントごとにまとめて [`notify`] へ渡す (webhook の [`crate::deliver::deliver_all`] と
/// 同じ控え)。返すのは (送れた数, 失敗した数) の合計
pub async fn notify_all(
    pg: &Arc<Mutex<PgClient>>,
    mailer: Option<&SharedMailer>,
    log: &LogSink,
    events: &[(Uuid, Event)],
) -> (usize, usize) {
    let mut tenants: Vec<Uuid> = vec![];
    for (t, _) in events {
        if !tenants.contains(t) {
            tenants.push(*t);
        }
    }
    let (mut sent, mut failed) = (0, 0);
    for t in tenants {
        let mine: Vec<Event> = events
            .iter()
            .filter(|(x, _)| *x == t)
            .map(|(_, e)| e.clone())
            .collect();
        let (s, f) = notify(pg, mailer, log, t, &mine).await;
        sent += s;
        failed += f;
    }
    (sent, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interrupted_has_driver_time_and_reasons() {
        let e = Event::new(
            "tenko_interrupted",
            json!({
                "timestamp": "2026-09-12T15:30:00Z",
                "data": {
                    "employee_name": "山田\r\n太郎",
                    "tenko_type": "pre_operation",
                    "reason": "体調\n不良",
                    "failed_items": ["temperature", "systolic", "diastolic", "illness", "fatigue", "sleep_deprivation", "other"],
                    "responsible_manager_name": "運行 管理者",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】点呼が中断されました");
        assert_eq!(
            body,
            "点呼が中断されました。\n\n\
             乗務員: 山田  太郎\n\
             点呼の種類: 乗務前\n\
             日時: 2026-09-13 00:30 (日本時間)\n\
             理由: 体調 不良\n\
             安全の判定で外れた項目: 体温、最高血圧、最低血圧、疾病、疲労、睡眠不足、other\n\
             運行管理者: 運行 管理者\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
    }

    #[test]
    fn interrupted_without_fields_says_unknown() {
        let e = Event::new("tenko_interrupted", json!({}));
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("乗務員: 不明\n"));
        assert!(body.contains("点呼の種類: 不明\n"));
        assert!(body.contains("日時: 不明 (日本時間)\n"));
        assert!(!body.contains("理由"));
        assert!(!body.contains("外れた項目"));
        assert!(!body.contains("運行管理者"));
        // 空の名前・読めない時刻・知らない点呼の種類
        let e = Event::new(
            "tenko_interrupted",
            json!({ "timestamp": "x", "data": { "employee_name": " ", "tenko_type": "remote", "failed_items": [] } }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("乗務員: 不明\n"));
        assert!(body.contains("点呼の種類: remote\n"));
        assert!(body.contains("日時: 不明 (日本時間)\n"));
    }

    #[test]
    fn inspection_ng_lists_ng_items_in_order() {
        let e = Event::new(
            "inspection_ng",
            json!({
                "timestamp": "2026-09-12T15:31:00Z",
                "data": {
                    "employee_name": "点検 次郎",
                    "inspection": {
                        "brakes": "ok", "tires": "ng", "lights": "ok", "steering": "ok",
                        "wipers": "ok", "mirrors": "ok", "horn": "ng", "seatbelts": "ok",
                        "inspected_at": "2026-09-12T15:30:00Z"
                    },
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】日常点検で NG がありました");
        assert_eq!(
            body,
            "日常点検で NG がありました。\n\n\
             乗務員: 点検 次郎\n\
             日時: 2026-09-13 00:30 (日本時間)\n\
             NG の項目: タイヤ、警音器\n\
             点呼は中止しました。\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // 点検の時刻が無ければ payload の時刻。NG の項目が読めなければ行を出さない
        let e = Event::new(
            "inspection_ng",
            json!({ "timestamp": "2026-09-12T15:31:00Z", "data": {} }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("日時: 2026-09-13 00:31 (日本時間)\n"));
        assert!(!body.contains("NG の項目"));
    }

    #[test]
    fn overdue_has_schedule_minutes_and_state() {
        let e = Event::new(
            "tenko_overdue",
            json!({
                "data": {
                    "employee_name": "遅延 三郎",
                    "tenko_type": "post_operation",
                    "scheduled_at": "2026-09-12T15:00:00Z",
                    "minutes_overdue": 61,
                    "session_id": null,
                    "responsible_manager_name": null,
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(
            subject,
            "【点呼の異常】点呼が予定の時刻を過ぎても完了していません"
        );
        assert_eq!(
            body,
            "点呼が予定の時刻を過ぎても完了していません。\n\n\
             乗務員: 遅延 三郎\n\
             点呼の種類: 乗務後\n\
             予定の時刻: 2026-09-13 00:00 (日本時間)\n\
             超過: 61 分\n\
             点呼の状態: 開始していない\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        let e = Event::new(
            "tenko_overdue",
            json!({ "data": { "session_id": "00000000-0000-0000-0000-000000000000" } }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("点呼の状態: 開始したが完了していない\n"));
        assert!(!body.contains("超過"));
    }

    #[test]
    fn it_tenko_pending_has_driver_start_and_location() {
        let e = Event::new(
            "it_tenko_pending",
            json!({
                "timestamp": "2026-11-17T23:05:00Z",
                "data": {
                    "employee_name": "着信 四郎",
                    "tenko_type": "normal",
                    "started_at": "2026-11-17T23:00:00Z",
                    "location": "第一\n営業所",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(
            subject,
            "【IT点呼通知】IT点呼 の着信がありました (運行管理者の判定待ち)"
        );
        assert_eq!(
            body,
            "IT点呼 の着信がありました (運行管理者の判定待ち)。\n\n\
             乗務員: 着信 四郎\n\
             点呼の種類: 通常\n\
             開始: 2026-11-18 08:00 (日本時間)\n\
             拠点: 第一 営業所\n\
             IT点呼 の画面で応答し、判定を保存してください。\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // 開始の時刻が無ければ payload の時刻。拠点が無ければ不明
        let e = Event::new(
            "it_tenko_pending",
            json!({ "timestamp": "2026-11-17T23:05:00Z", "data": { "location": " " } }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("開始: 2026-11-18 08:05 (日本時間)\n"));
        assert!(body.contains("拠点: 不明\n"));
        assert!(body.contains("点呼の種類: 不明\n"));
    }

    #[test]
    fn escalated_has_reason_and_values_with_baselines() {
        let e = Event::new(
            "tenko_escalated",
            json!({
                "timestamp": "2026-12-13T22:10:00Z",
                "data": {
                    "session_id": "00000000-0000-0000-0000-000000000000",
                    "employee_id": "00000000-0000-0000-0000-000000000001",
                    "employee_name": "切替 五郎",
                    "tenko_type": "pre_operation",
                    "reason": "体温が平時の値の\n許容幅を超えている",
                    "systolic": 150,
                    "diastolic": 95,
                    "temperature": 37.8,
                    "baseline_systolic": 128,
                    "baseline_diastolic": 82,
                    "baseline_temperature": 36.4,
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】遠隔点呼に切り替えました");
        assert_eq!(
            body,
            "遠隔点呼に切り替えました。\n\n\
             乗務員: 切替 五郎\n\
             点呼の種類: 乗務前\n\
             日時: 2026-12-14 07:10 (日本時間)\n\
             理由: 体温が平時の値の 許容幅を超えている\n\
             最高血圧: 150 mmHg (平時の値: 128 mmHg)\n\
             最低血圧: 95 mmHg (平時の値: 82 mmHg)\n\
             体温: 37.8 ℃ (平時の値: 36.4 ℃)\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
    }

    #[test]
    fn escalated_without_values_omits_their_lines() {
        // 名前・時刻・理由・値が無い。平時の値だけの項目・数でない値は行を出さない。平時の値が無ければ測った値だけ
        let e = Event::new(
            "tenko_escalated",
            json!({
                "data": {
                    "temperature": 38.1,
                    "systolic": null,
                    "baseline_systolic": 128,
                    "diastolic": "95",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】遠隔点呼に切り替えました");
        assert_eq!(
            body,
            "遠隔点呼に切り替えました。\n\n\
             乗務員: 不明\n\
             点呼の種類: 不明\n\
             日時: 不明 (日本時間)\n\
             体温: 38.1 ℃\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
    }

    #[test]
    fn remote_tenko_pending_has_driver_start_and_location() {
        let e = Event::new(
            "remote_tenko_pending",
            json!({
                "timestamp": "2026-12-15T23:05:00Z",
                "data": {
                    "session_id": "00000000-0000-0000-0000-000000000000",
                    "employee_id": "00000000-0000-0000-0000-000000000001",
                    "employee_name": "遠隔 六郎",
                    "tenko_type": "pre_operation",
                    "started_at": "2026-12-15T23:00:00Z",
                    "location": "第二営業所",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(
            subject,
            "【IT点呼通知】遠隔点呼 の着信がありました (運行管理者の判定待ち)"
        );
        assert_eq!(
            body,
            "遠隔点呼 の着信がありました (運行管理者の判定待ち)。\n\n\
             乗務員: 遠隔 六郎\n\
             点呼の種類: 乗務前\n\
             開始: 2026-12-16 08:00 (日本時間)\n\
             拠点: 第二営業所\n\
             遠隔点呼 の画面で判定を保存してください。\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
    }

    #[test]
    fn judged_has_verdict_manager_and_optional_lines() {
        // NG: 確認の方法・理由・代替措置まで
        let e = Event::new(
            "tenko_judged",
            json!({
                "timestamp": "2026-12-15T23:20:00Z",
                "data": {
                    "session_id": "00000000-0000-0000-0000-000000000000",
                    "employee_id": "00000000-0000-0000-0000-000000000001",
                    "employee_name": "判定 七郎",
                    "tenko_type": "post_operation",
                    "tenko_method": "IT点呼",
                    "judgment": "ng",
                    "judged_by_name": "運行 管理者",
                    "judgment_method": "in_person",
                    "reason": "体調\n不良",
                    "alternative_measure": "交代の乗務員",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【IT点呼通知】IT点呼 の判定: 従事できない");
        assert_eq!(
            body,
            "IT点呼 の判定: 従事できない。\n\n\
             乗務員: 判定 七郎\n\
             点呼の種類: 乗務後\n\
             点呼の方法: IT点呼\n\
             判定: 従事できない\n\
             判定した運行管理者: 運行 管理者\n\
             判定の時刻: 2026-12-16 08:20 (日本時間)\n\
             確認の方法: 対面\n\
             理由: 体調 不良\n\
             代替措置: 交代の乗務員\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // OK: 値の無い行は出さない。判定した人が空なら不明
        let e = Event::new(
            "tenko_judged",
            json!({
                "timestamp": "2026-12-15T23:20:00Z",
                "data": {
                    "employee_name": "判定 七郎",
                    "tenko_type": "pre_operation",
                    "tenko_method": "遠隔点呼",
                    "judgment": "ok",
                    "judged_by_name": " ",
                    "judgment_method": null,
                    "reason": null,
                    "alternative_measure": null,
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【IT点呼通知】遠隔点呼 の判定: 従事できる");
        assert_eq!(
            body,
            "遠隔点呼 の判定: 従事できる。\n\n\
             乗務員: 判定 七郎\n\
             点呼の種類: 乗務前\n\
             点呼の方法: 遠隔点呼\n\
             判定: 従事できる\n\
             判定した運行管理者: 不明\n\
             判定の時刻: 2026-12-16 08:20 (日本時間)\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // 方法・判定が無い・知らない確認の方法
        let e = Event::new(
            "tenko_judged",
            json!({ "data": { "judgment_method": "it" } }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【IT点呼通知】点呼 の判定: 不明");
        assert!(body.contains("確認の方法: IT点呼\n"));
        assert!(!body.contains("点呼の方法"));
        let e = Event::new(
            "tenko_judged",
            json!({ "data": { "judgment": "hold", "judgment_method": "phone" } }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【IT点呼通知】点呼 の判定: hold");
        assert!(body.contains("確認の方法: phone\n"));
    }

    #[test]
    fn route_splits_into_four_groups() {
        for t in [IT_TENKO_PENDING, REMOTE_TENKO_PENDING, TENKO_JUDGED] {
            assert_eq!(route(t), ("IT点呼通知", "【IT点呼通知】"));
        }
        assert_eq!(route(TENKO_COMPLETED), ("通常点呼通知", "【通常点呼通知】"));
        assert_eq!(route(EQUIPMENT_FAILURE), ("機器故障", "【機器故障】"));
        for t in [
            TENKO_ESCALATED,
            TENKO_CANCELLED,
            SAFETY_JUDGMENT_FAIL,
            "tenko_interrupted",
            "inspection_ng",
            "tenko_overdue",
        ] {
            assert_eq!(route(t), ("点呼の異常", "【点呼の異常】"));
        }
        // notify が回るグループは route の行き先の全部 (重なりなし)
        let groups: Vec<&str> = GROUPS.iter().map(|(g, _)| *g).collect();
        assert_eq!(
            groups,
            ["点呼の異常", "IT点呼通知", "通常点呼通知", "機器故障"]
        );
        for (g, prefix) in GROUPS {
            assert_eq!(prefix, format!("【{g}】"));
        }
    }

    #[test]
    fn mail_flag_false_only_skips() {
        let with = |v: Value| Event::new(TENKO_CANCELLED, json!({ "mail": v }));
        assert!(!mail_wanted(&with(json!(false))));
        assert!(mail_wanted(&with(json!(true))));
        assert!(mail_wanted(&with(json!("false"))));
        assert!(mail_wanted(&Event::new(TENKO_CANCELLED, json!({}))));
        // data の中の mail は見ない
        assert!(mail_wanted(&Event::new(
            TENKO_CANCELLED,
            json!({ "data": { "mail": false } })
        )));
    }

    #[test]
    fn completed_has_method_and_time() {
        let e = Event::new(
            TENKO_COMPLETED,
            json!({
                "timestamp": "2026-12-16T00:00:00Z",
                "data": {
                    "session_id": "00000000-0000-0000-0000-000000000000",
                    "employee_name": "完了 八郎",
                    "tenko_type": "pre_operation",
                    "tenko_method": "自動点呼",
                    "completed_at": "2026-12-15T23:59:00Z",
                    "responsible_manager_name": "運行 管理者",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【通常点呼通知】点呼が完了しました");
        assert_eq!(
            body,
            "点呼が完了しました。\n\n\
             乗務員: 完了 八郎\n\
             点呼の種類: 乗務前\n\
             点呼の方法: 自動点呼\n\
             完了: 2026-12-16 08:59 (日本時間)\n\
             運行管理者: 運行 管理者\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // 完了の時刻が無ければ payload の時刻。方法が無ければ行を出さない
        let e = Event::new(
            TENKO_COMPLETED,
            json!({ "timestamp": "2026-12-16T00:00:00Z", "data": {} }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("完了: 2026-12-16 09:00 (日本時間)\n"));
        assert!(!body.contains("点呼の方法"));
    }

    #[test]
    fn cancelled_has_reason() {
        let e = Event::new(
            TENKO_CANCELLED,
            json!({
                "timestamp": "2026-12-16T01:00:00Z",
                "data": {
                    "employee_name": "取消 九郎",
                    "tenko_type": "post_operation",
                    "cancel_reason": "放置のため\n取消",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】点呼が取り消されました");
        assert_eq!(
            body,
            "点呼が取り消されました。\n\n\
             乗務員: 取消 九郎\n\
             点呼の種類: 乗務後\n\
             日時: 2026-12-16 10:00 (日本時間)\n\
             取消の理由: 放置のため 取消\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        let (_, body) = compose(&Event::new(TENKO_CANCELLED, json!({}))).unwrap();
        assert!(!body.contains("取消の理由"));
        assert!(body.contains("日時: 不明 (日本時間)\n"));
    }

    #[test]
    fn safety_judgment_fail_lists_items() {
        let e = Event::new(
            SAFETY_JUDGMENT_FAIL,
            json!({
                "timestamp": "2026-12-16T01:00:00Z",
                "data": {
                    "employee_name": "判定 十郎",
                    "tenko_type": "pre_operation",
                    "failed_items": ["temperature", "illness"],
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【点呼の異常】安全運転の判定が不合格になりました");
        assert_eq!(
            body,
            "安全運転の判定が不合格になりました。\n\n\
             乗務員: 判定 十郎\n\
             点呼の種類: 乗務前\n\
             日時: 2026-12-16 10:00 (日本時間)\n\
             外れた項目: 体温、疾病\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        let (_, body) = compose(&Event::new(SAFETY_JUDGMENT_FAIL, json!({}))).unwrap();
        assert!(!body.contains("外れた項目"));
    }

    #[test]
    fn equipment_failure_with_and_without_session() {
        let e = Event::new(
            EQUIPMENT_FAILURE,
            json!({
                "timestamp": "2026-12-16T02:00:00Z",
                "data": {
                    "session_id": null,
                    "employee_name": null,
                    "failure_id": "00000000-0000-0000-0000-000000000000",
                    "failure_type": "kiosk_offline",
                    "description": "通信が\n途切れた",
                    "device_name": "第一営業所のキオスク",
                    "detected_at": "2026-12-16T01:55:00Z",
                }
            }),
        );
        let (subject, body) = compose(&e).unwrap();
        assert_eq!(subject, "【機器故障】機器故障を記録しました");
        assert_eq!(
            body,
            "機器故障を記録しました。\n\n\
             故障の種類: キオスクのオフライン\n\
             内容:\n\u{3000}通信が\n\u{3000}途切れた\n\
             機器: 第一営業所のキオスク\n\
             検出: 2026-12-16 10:55 (日本時間)\n\n\
             このメールは自動点呼の記録から送っています。\n"
        );
        // 内容の改行の扱い (改行の種類・空行・1 行・ほかの行を偽る文)
        for (description, expected) in [
            (
                "一\r\n二\r三",
                "内容:\n\u{3000}一\n\u{3000}二\n\u{3000}三\n",
            ),
            (
                "\r\n \n一\n\n\u{3000}\r\n\n二\n \n\n",
                "内容:\n\u{3000}一\n\n\u{3000}二\n",
            ),
            ("通信が途切れた", "内容: 通信が途切れた\n"),
            // 空行を片付けて 1 行になれば 1 行の形
            ("\n通信が途切れた\r\n\n", "内容: 通信が途切れた\n"),
            ("\r\n \u{3000}\n", "内容: 不明\n"),
            (
                "画面が消えた\n機器: 偽",
                "内容:\n\u{3000}画面が消えた\n\u{3000}機器: 偽\n",
            ),
        ] {
            let e = Event::new(
                EQUIPMENT_FAILURE,
                json!({"data": {"description": description, "device_name": "本物"}}),
            );
            let (_, body) = compose(&e).unwrap();
            assert!(
                body.contains(&format!("\n{expected}機器: 本物\n")),
                "{description:?}: {body}"
            );
            // 頭が「機器: 」の行は本物の 1 行だけ
            let devices: Vec<_> = body.lines().filter(|l| l.starts_with("機器: ")).collect();
            assert_eq!(devices, ["機器: 本物"]);
        }
        // 点呼に結び付く故障は乗務員と運行管理者を載せる。機器・検出の時刻が無ければ行を出さない / payload の時刻
        let e = Event::new(
            EQUIPMENT_FAILURE,
            json!({
                "timestamp": "2026-12-16T02:00:00Z",
                "data": {
                    "employee_name": "故障 一郎",
                    "responsible_manager_name": "運行 管理者",
                    "failure_type": "manual_report",
                }
            }),
        );
        let (_, body) = compose(&e).unwrap();
        assert!(body.contains("故障の種類: 手動の報告\n"));
        assert!(body.contains("内容: 不明\n"));
        assert!(!body.contains("機器:"));
        assert!(body.contains("検出: 2026-12-16 11:00 (日本時間)\n"));
        assert!(body.contains("乗務員: 故障 一郎\n運行管理者: 運行 管理者\n"));
    }

    #[test]
    fn failure_type_labels() {
        for (t, label) in [
            ("face_recognition_error", "顔認証のエラー"),
            ("measurement_recording_failed", "測定の記録の失敗"),
            ("kiosk_offline", "キオスクのオフライン"),
            ("database_sync_error", "データベースの同期のエラー"),
            ("webhook_delivery_failed", "Webhook の送信の失敗"),
            ("session_state_error", "点呼のセッションの状態のエラー"),
            ("photo_storage_error", "写真の保存のエラー"),
            ("printer_error", "印刷のエラー"),
            ("manual_report", "手動の報告"),
            ("other", "other"),
        ] {
            assert_eq!(failure_type_label(Some(t)), label);
        }
        assert_eq!(failure_type_label(None), UNKNOWN);
        // 自動印刷の失敗 (Refs ippoan/alc-app#1191) を記録できる
        assert!(crate::failures::FAILURE_TYPES.contains(&"printer_error"));
        // 記録できる種類はすべて表示を持つ
        for t in crate::failures::FAILURE_TYPES {
            assert_ne!(failure_type_label(Some(t)), t);
        }
    }

    #[test]
    fn other_events_are_not_mailed() {
        for t in ["alcohol_detected", "report_submitted"] {
            assert_eq!(compose(&Event::new(t, json!({}))), None);
        }
    }
}
