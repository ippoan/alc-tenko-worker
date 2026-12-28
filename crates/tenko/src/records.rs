//! 点呼の記録 (rust の `alc_tenko::tenko_records`・repo/tenko_records.rs の写し)。
//!
//! - `GET /tenko/records` (`?employee_id=&tenko_type=&status=&tenko_method=&device_id=&office_id=&with_instruction=&date_from=&date_to=&page=&per_page=`)
//!   — 一覧 (記録の新しい順)。端末・営業所は記録の測定 (`record_data` の `measurement_id`) の端末で絞る (Refs ippoan/alc-app#676)。
//!   `with_instruction=true` は指示事項のある記録だけ (Refs ippoan/alc-app#1317)
//!   期間 (`date_from`・`date_to`) は点呼の開始 (セッションの `started_at`。NULL なら記録の時刻) で比べる
//! - `GET /tenko/records/csv` — 同じ絞り込みの全件の CSV (BOM 付き。時刻は日本時間 (+09:00) の RFC 3339)。
//!   `?format=ja` で見出しと値を日本語にする (時刻の形は同じ。それ以外の値は既定の形式)。判定 (運行管理者の OK/NG・理由・判定した人の名前・
//!   代替措置) は記録に紐づく判定の表 (alc-migrations 220。追記だけ) の最新の行から、無ければ点呼のセッションから引き、
//!   対面で確定した IT点呼 は点呼方法を「対面点呼」に読み替える
//!
//! rust との違い: 絞り込みは文を組み立てず `($n IS NULL OR ...)` の 1 文にした。1 件の取得 (`/tenko/records/{id}`) は
//! 呼び手が無く rust-alc-api#781 で消したので持たない。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use alc_worker_db::PgClient;
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, FixedOffset, Utc};
use const_format::concatcp;
use serde::{Deserialize, Serialize};
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::models::{paging, record, with_bom, Arg, TenkoRecord, RECORD_COLUMNS};
use crate::{set_device_dev, AppState};

/// 点呼方法 `IT点呼`
pub const TENKO_METHOD_IT: &str = "IT点呼";
/// 記録簿の CSV に出す点呼方法。対面で確定した IT点呼 の記録だけをこの値に読み替える (DB には書かない)
pub const TENKO_METHOD_IN_PERSON: &str = "対面点呼";
/// 判定の確認の方法: 本人が来て対面で確認した
pub const JUDGMENT_METHOD_IN_PERSON: &str = "in_person";

/// rust の `TenkoRecordFilter`
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RecordFilter {
    pub employee_id: Option<Uuid>,
    pub tenko_type: Option<String>,
    pub status: Option<String>,
    /// 点呼方法 (記録の生の値で比べる。CSV の「対面点呼」の読み替えはしない)
    pub tenko_method: Option<String>,
    /// 記録の測定の端末
    pub device_id: Option<String>,
    /// その営業所に所属する端末 (`tenko_office_devices`) の測定の記録
    pub office_id: Option<Uuid>,
    /// true なら指示事項のある記録だけ (alc-app の「指示事項」タブ。Refs ippoan/alc-app#1317)
    pub with_instruction: Option<bool>,
    pub date_from: Option<DateTime<Utc>>,
    pub date_to: Option<DateTime<Utc>>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

/// CSV の形式の問い合わせ (`?format=ja`)
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FormatQuery {
    pub format: Option<String>,
}

/// rust の `TenkoRecordsResponse`
#[derive(Debug, Serialize)]
pub struct RecordsResponse {
    pub records: Vec<TenkoRecord>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub mod sql {
    use super::*;

    /// 期間の絞り込みで比べる時刻: 記録に結ばれた点呼のセッションの開始 (`started_at`。画面の点呼の一覧と同じ基準)。
    /// 開始が NULL のセッションの記録は記録の時刻 (`recorded_at`) に倒す (記録とセッションは (tenant_id, session_id) の FK で
    /// 結ばれているので、セッションが引けない記録は無い)。並び順は記録の時刻のまま
    pub const PERIOD_AT: &str = "COALESCE((SELECT s2.started_at FROM alc_api.tenko_sessions s2 \
         WHERE s2.id = r.session_id AND s2.tenant_id = r.tenant_id), r.recorded_at)";

    /// 絞り込み ($1 tenant_id / $2 employee_id / $3 tenko_type / $4 status / $5 date_from / $6 date_to ([`PERIOD_AT`]) /
    /// $7 tenko_method / $8 device_id / $9 office_id / $10 with_instruction (true で指示事項のある記録だけ)。NULL は絞らない)。端末・営業所は記録の測定 ([`MEASUREMENT_ID`]、
    /// 同じテナント) の端末で見る (点呼の一覧 (alc-measurements-worker) と同じ考え方)。測定の無い記録は端末・営業所を
    /// 選ぶと出ない。営業所は 1 台が複数の営業所に所属できるので IN で見る
    pub const WHERE: &str = concatcp!(
        "r.tenant_id = $1 \
         AND ($2::uuid IS NULL OR r.employee_id = $2) \
         AND ($3::text IS NULL OR r.tenko_type = $3) \
         AND ($4::text IS NULL OR r.status = $4) \
         AND ($5::timestamptz IS NULL OR ",
        PERIOD_AT,
        " >= $5) \
         AND ($6::timestamptz IS NULL OR ",
        PERIOD_AT,
        " <= $6) \
         AND ($7::text IS NULL OR r.tenko_method = $7) \
         AND (($8::text IS NULL AND $9::uuid IS NULL) OR EXISTS (SELECT 1 FROM alc_api.measurements mm \
             WHERE mm.tenant_id = r.tenant_id AND mm.id = ",
        MEASUREMENT_ID,
        " AND ($8::text IS NULL OR mm.device_id = $8) \
             AND ($9::uuid IS NULL OR mm.device_id IN (SELECT d.device_id FROM alc_api.tenko_office_devices d \
                 WHERE d.tenant_id = r.tenant_id AND d.office_id = $9)))) \
         AND ($10::bool IS NOT TRUE OR btrim(r.instruction) <> '')"
    );

    pub const COUNT: &str = concatcp!("SELECT COUNT(*) FROM alc_api.tenko_records r WHERE ", WHERE);

    /// 一覧 ($11 件数 / $12 飛ばす件数)
    pub const LIST: &str = concatcp!(
        "SELECT ",
        RECORD_COLUMNS,
        " FROM alc_api.tenko_records r WHERE ",
        WHERE,
        " ORDER BY r.recorded_at DESC LIMIT $11 OFFSET $12"
    );

    /// 記録時のセッションの JSON (`record_data`) の `measurement_id` (UUID の形のときだけ。ほかは NULL で、測定を引かない)。
    /// 記録は改ざん防止で更新できないので、血圧の測定時刻は記録に足さず CSV のたびに測定から引く
    pub const MEASUREMENT_ID: &str = "CASE WHEN r.record_data->>'measurement_id' ~* \
         '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
         THEN (r.record_data->>'measurement_id')::uuid END";

    /// CSV (全件)。判定・理由・確認の方法・判定した人の名前・代替措置は、記録に紐づく判定の表 (alc-migrations 220。
    /// 追記だけ) の最新の行から引く。その表に行が無い記録 (220 より前の判定・判定なし) はセッションと社員から引く。
    /// 末尾に最初の行の判定・理由・判定した人・時刻と、最新の行の時刻を足す (要件 22「最初と最新が残る」。Refs ippoan/alc-app#722)。
    /// 最後に記録の測定の血圧の時刻・医療の測定の時刻 (測定は同じテナントの行だけ。Refs ippoan/alc-app#676) と [`MEDIA_FLAGS`]
    /// 本人確認の顔写真・監視カメラの切り出し・吹きかけの録画があるかの印 (Refs ippoan/alc-app#676。ト・チ)。
    /// 本人確認は記録のセッションの `tenko_identity_events` (alc-migrations 221)、切り出しは alc-cam の
    /// `GET /tenko-identity` と同じ結び (`cam_clip_events` の `source_table = 'tenko_identity_events'`) で、
    /// 取れた切り出し (`cam_clips.status = 'ready'`) だけを数える。吹きかけの録画は記録の測定 (`m`) の `video_url`
    pub const MEDIA_FLAGS: &str = "EXISTS (SELECT 1 FROM alc_api.tenko_identity_events ti \
             WHERE ti.tenant_id = r.tenant_id AND ti.session_id = r.session_id AND ti.face_photo_url IS NOT NULL), \
         EXISTS (SELECT 1 FROM alc_api.tenko_identity_events ti \
             JOIN alc_api.cam_clip_events ce ON ce.tenant_id = ti.tenant_id \
                 AND ce.source_table = 'tenko_identity_events' AND ce.source_id = ti.id \
             JOIN alc_api.cam_clips c ON c.tenant_id = ce.tenant_id AND c.id = ce.clip_id AND c.status = 'ready' \
             WHERE ti.tenant_id = r.tenant_id AND ti.session_id = r.session_id), \
         m.video_url IS NOT NULL";

    /// 親の点呼の記録 (CSV の最後の列)。中断を再開した子の点呼はセッションに親 (`parent_session_id`、alc-migrations 259) を持つ。
    /// `tenko_records.session_id` は一意でないので、親のセッションの記録のうち最新の 1 件
    pub const PARENT_RECORD: &str =
        " LEFT JOIN LATERAL (SELECT pr.id FROM alc_api.tenko_records pr \
         WHERE pr.tenant_id = r.tenant_id AND pr.session_id = s.parent_session_id \
         ORDER BY pr.recorded_at DESC LIMIT 1) p ON true";

    pub const CSV: &str = concatcp!(
        "SELECT ",
        RECORD_COLUMNS,
        ", CASE WHEN j.id IS NULL THEN s.manager_judgment ELSE j.judgment END, \
         CASE WHEN j.id IS NULL THEN s.manager_judgment_reason ELSE j.reason END, \
         CASE WHEN j.id IS NULL THEN s.manager_judgment_method ELSE j.method END, \
         CASE WHEN j.id IS NULL THEN e.name ELSE j.judged_by_name END, \
         j.alternative_measure, \
         f.judgment, f.reason, f.judged_by_name, f.created_at, j.created_at, \
         m.bp_measured_at, m.medical_measured_at, ",
        MEDIA_FLAGS,
        ", p.id FROM alc_api.tenko_records r \
         LEFT JOIN alc_api.tenko_sessions s ON s.id = r.session_id AND s.tenant_id = r.tenant_id \
         LEFT JOIN alc_api.employees e ON e.id = s.manager_judgment_by AND e.tenant_id = r.tenant_id \
         LEFT JOIN LATERAL (SELECT jj.id, jj.judgment, jj.reason, jj.method, jj.judged_by_name, jj.alternative_measure, jj.created_at \
             FROM alc_api.tenko_record_judgments jj WHERE jj.tenant_id = r.tenant_id AND jj.record_id = r.id \
             ORDER BY jj.created_at DESC, jj.id DESC LIMIT 1) j ON true \
         LEFT JOIN LATERAL (SELECT jf.judgment, jf.reason, jf.judged_by_name, jf.created_at \
             FROM alc_api.tenko_record_judgments jf WHERE jf.tenant_id = r.tenant_id AND jf.record_id = r.id \
             ORDER BY jf.created_at, jf.id LIMIT 1) f ON true \
         LEFT JOIN alc_api.measurements m ON m.tenant_id = r.tenant_id AND m.id = ",
        MEASUREMENT_ID,
        PARENT_RECORD,
        " WHERE ",
        WHERE,
        " ORDER BY r.recorded_at DESC"
    );
}

fn filter_args<'a>(tenant_id: &'a Uuid, f: &'a RecordFilter) -> [Arg<'a>; 10] {
    [
        (tenant_id, Type::UUID),
        (&f.employee_id, Type::UUID),
        (&f.tenko_type, Type::TEXT),
        (&f.status, Type::TEXT),
        (&f.date_from, Type::TIMESTAMPTZ),
        (&f.date_to, Type::TIMESTAMPTZ),
        (&f.tenko_method, Type::TEXT),
        (&f.device_id, Type::TEXT),
        (&f.office_id, Type::UUID),
        (&f.with_instruction, Type::BOOL),
    ]
}

/// 件数と 1 ページぶん
pub async fn list(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    filter: RecordFilter,
    limit: i64,
    offset: i64,
) -> Result<(i64, Vec<TenkoRecord>), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let args = filter_args(&tenant_id, &filter);
            let total: i64 = tx.query_typed_one(sql::COUNT, &args).await?.get(0);
            let mut page_args = args.to_vec();
            page_args.push((&limit, Type::INT8));
            page_args.push((&offset, Type::INT8));
            let rows = tx.query_typed(sql::LIST, &page_args).await?;
            Ok((total, rows.iter().map(|r| record(r, false)).collect()))
        })
    })
    .await
}

/// CSV の行 (判定つき)
pub async fn list_for_csv(
    pg: &mut PgClient,
    tenant_id: Uuid,
    dev: bool,
    filter: RecordFilter,
) -> Result<Vec<TenkoRecord>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            set_device_dev(tx, dev).await?;
            let rows = tx
                .query_typed(sql::CSV, &filter_args(&tenant_id, &filter))
                .await?;
            Ok(rows.iter().map(|r| record(r, true)).collect())
        })
    })
    .await
}

/// CSV に出す点呼方法: IT点呼 の記録を運行管理者が対面で確定したときだけ「対面点呼」。ほかは記録の値のまま
pub fn csv_tenko_method<'a>(tenko_method: &'a str, judgment_method: Option<&str>) -> &'a str {
    if tenko_method == TENKO_METHOD_IT && judgment_method == Some(JUDGMENT_METHOD_IN_PERSON) {
        TENKO_METHOD_IN_PERSON
    } else {
        tenko_method
    }
}

/// record_data (記録時のセッションの JSON) の文字列の値。無い / NULL は空欄
fn record_data_str(record_data: &serde_json::Value, key: &str) -> String {
    record_data
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// 自己申告の 3 欄 (無ければ None = 空欄)
fn declaration(v: Option<&serde_json::Value>) -> [Option<bool>; 3] {
    let flag = |key: &str| v.and_then(|v| v.get(key)).and_then(|b| b.as_bool());
    [flag("illness"), flag("fatigue"), flag("sleep_deprivation")]
}

/// 安全の判定の状態と、通らなかった項目 (`;` 区切り)
fn judgment(v: Option<&serde_json::Value>) -> (String, String) {
    let Some(v) = v else {
        return (String::new(), String::new());
    };
    let status = v
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let items = v
        .get("failed_items")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|i| i.as_str())
                .collect::<Vec<_>>()
                .join(";")
        })
        .unwrap_or_default();
    (status, items)
}

/// 安全の判定の基準値との差 (`medical_diffs` の 1 つ。測っていない・基準値が無い・判定が無ければ空欄)
fn diff(v: Option<&serde_json::Value>, key: &str) -> String {
    v.and_then(|v| v.get("medical_diffs"))
        .and_then(|d| d.get(key))
        .filter(|n| n.is_number())
        .map_or(String::new(), |n| n.to_string())
}

/// 日常点検の結果 (1 つでも ng なら ng。無ければ空欄)
fn inspection(v: Option<&serde_json::Value>) -> String {
    const ITEMS: [&str; 8] = [
        "brakes",
        "tires",
        "lights",
        "steering",
        "wipers",
        "mirrors",
        "horn",
        "seatbelts",
    ];
    v.map(|v| {
        let ng = ITEMS
            .iter()
            .any(|k| v.get(k).and_then(|s| s.as_str()) == Some("ng"));
        if ng { "ng" } else { "ok" }.to_string()
    })
    .unwrap_or_default()
}

/// 血圧の測定元: 測定台で事前に測った血圧を点呼に写した
pub const BP_SOURCE_PRIOR: &str = "事前測定";
/// 血圧の測定元: 点呼のときに測った
pub const BP_SOURCE_AT_TENKO: &str = "点呼時";

/// 血圧の測定時刻と測定元 (Refs ippoan/alc-app#676)。血圧の値が無い記録 (業務後点呼など) は両方空欄。
/// 測定台の血圧を写した測定は `bp_measured_at` が入り、医療の測定の時刻 (体温) と違う → 「事前測定」。
/// それ以外 (`bp_measured_at` が無い古い測定・同じ時刻) は「点呼時」で、時刻は医療の測定の時刻
pub fn bp_source(r: &TenkoRecord) -> (Option<DateTime<Utc>>, &'static str) {
    if r.systolic.is_none() && r.diastolic.is_none() {
        return (None, "");
    }
    let source = match r.bp_measured_at {
        Some(bp) if Some(bp) != r.medical_measured_at => BP_SOURCE_PRIOR,
        _ => BP_SOURCE_AT_TENKO,
    };
    (r.bp_measured_at.or(r.medical_measured_at), source)
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or(String::new(), |v| v.to_string())
}

/// 時刻は日本時間 (+09:00) の RFC 3339 (形式によらない)。無ければ空欄
pub(crate) fn time(v: Option<DateTime<Utc>>) -> String {
    v.map_or(String::new(), |t| {
        t.with_timezone(&FixedOffset::east_opt(9 * 3600).expect("+09:00"))
            .to_rfc3339()
    })
}

/// CSV の形式。既定 = 英語の見出し・値のまま、`?format=ja` = 見出しと値を日本語に
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsvFormat {
    Default,
    Ja,
}

impl CsvFormat {
    /// `?format=` の値 (`ja` だけが日本語。ほかは既定)
    pub fn from_query(v: Option<&str>) -> Self {
        if v == Some("ja") {
            Self::Ja
        } else {
            Self::Default
        }
    }

    /// 真偽値: 既定は true / false、日本語は あり / なし。無ければ空欄
    fn flag(self, v: Option<bool>) -> String {
        match (self, v) {
            (_, None) => String::new(),
            (Self::Default, Some(b)) => b.to_string(),
            (Self::Ja, Some(true)) => "あり".into(),
            (Self::Ja, Some(false)) => "なし".into(),
        }
    }

    /// 列挙の値: 日本語のときだけ表 (画面の表示名) で引く。表に無い値・空はそのまま
    fn label(self, v: String, table: &[(&str, &str)]) -> String {
        match self {
            Self::Default => v,
            Self::Ja => ja::lookup(v, table),
        }
    }
}

/// 日本語の CSV の見出しと値の表示名 (alc-app の画面と同じ語。Refs ippoan/alc-app#676)
pub mod ja {
    /// 表で引く (無ければそのまま)
    pub fn lookup(v: String, table: &[(&str, &str)]) -> String {
        table
            .iter()
            .find(|(k, _)| *k == v)
            .map_or(v, |(_, l)| (*l).to_string())
    }

    /// 点呼種別 (alc-app の `tenkoTypeLabel`)
    pub const TENKO_TYPE: &[(&str, &str)] = &[
        ("pre_operation", "業務前"),
        ("post_operation", "業務後"),
        ("normal", "通常"),
    ];
    /// 状態 (alc-app の `tenkoStatusLabel`。取消は [`ABORT_CANCEL_REASONS`] で中止と取消に分ける)
    pub const STATUS: &[(&str, &str)] = &[("completed", "完了"), ("interrupted", "中断")];
    /// 中止 (乗務員の側の理由で止めた) として扱う取消の理由 (alc-app の `isTenkoAborted`)
    pub const ABORT_CANCEL_REASONS: [&str; 2] = ["アルコール検知", "日常点検異常"];
    /// 「中断で終了」した記録 (record_data に `interrupt_closed_at`) の状態。status によらずこれ
    pub const INTERRUPT_CLOSED: &str = "中断で終了";
    /// 安全判定 (点呼の詳細の表示)
    pub const SAFETY: &[(&str, &str)] = &[("pass", "合格"), ("fail", "不合格")];
    /// 安全判定の不合格項目のうち自己申告 (点呼の詳細の `selfDeclarationLabel`)
    pub const FAILED_ITEM: &[(&str, &str)] = &[
        ("illness", "疾病"),
        ("fatigue", "疲労"),
        ("sleep_deprivation", "睡眠不足"),
    ];
    /// 運行管理者の判定・日常点検 (点呼の詳細の表示)
    pub const OK_NG: &[(&str, &str)] = &[("ok", "OK"), ("ng", "NG")];
    /// 車番の取得元 (点呼の詳細の `vehicleSourceLabel`)
    pub const VEHICLE_SOURCE: &[(&str, &str)] = &[
        ("carins", "車検証"),
        ("schedule", "予定"),
        ("manual", "入力"),
    ];
    /// 車検証の照合方法 (点呼の一覧の `carinsMatchedByLabel`)
    pub const MATCHED_BY: &[(&str, &str)] = &[
        ("cert_no", "管理番号"),
        ("car_id", "車両 ID"),
        ("none", "未登録"),
    ];

    /// 状態。取消は理由が中止の語なら「中止」、ほかは「取消」
    pub fn status(status: String, cancel_reason: &str) -> String {
        if status == "cancelled" {
            if ABORT_CANCEL_REASONS.contains(&cancel_reason) {
                "中止"
            } else {
                "取消"
            }
            .to_string()
        } else {
            lookup(status, STATUS)
        }
    }

    /// アルコール判定 (alc-app の `alcoholResultLabel`。値が無ければ 0 とみなす)
    pub fn alcohol(result: String, value: Option<f64>) -> String {
        match result.as_str() {
            "normal" | "pass" if value.unwrap_or(0.0) > 0.0 => "検知".into(),
            "normal" | "pass" => "正常".into(),
            "fail" | "over" => "検知".into(),
            "error" => "測定エラー".into(),
            _ => result,
        }
    }
}

/// CSV の見出し (rust の 39 列 + 自己点検表の 8 列。record_data から読む 9 列のあとに、安全の判定の基準値との差 3 列
/// (業務前 二十三 ヌ。`safety_judgment.medical_diffs`))、判定の最初と最新の 5 列、血圧の測定時刻・測定元の 2 列、
/// 本人確認の写真・録画と吹きかけの録画の有無の 3 列 ([`sql::MEDIA_FLAGS`])、親の点呼の記録の ID ([`sql::PARENT_RECORD`])、
/// 「中断で終了」の理由・終了した運行管理者・時刻の 3 列 (record_data から。業務前 二十・二十三 のタ。[`interrupt_closed_at`])、
/// 乗務員が入力欄に打った車両番号 (record_data から。候補を自動で選んだときも打った値のまま。無い古い記録は空)
pub const CSV_HEADER: [&str; 62] = [
    "record_id",
    "employee_name",
    "tenko_type",
    "tenko_method",
    "status",
    "responsible_manager_name",
    "started_at",
    "completed_at",
    "location",
    "alcohol_result",
    "alcohol_value",
    "alcohol_has_face_photo",
    "temperature",
    "systolic",
    "diastolic",
    "pulse",
    "instruction",
    "instruction_confirmed_at",
    "report_vehicle_road_status",
    "report_driver_alternation",
    "report_no_report",
    "self_declaration_illness",
    "self_declaration_fatigue",
    "self_declaration_sleep",
    "safety_judgment_status",
    "safety_judgment_failed_items",
    "manager_judgment",
    "manager_judgment_reason",
    "manager_judgment_by_name",
    "daily_inspection_status",
    "interrupted_at",
    "resumed_at",
    "resume_reason",
    "recorded_at",
    "record_hash",
    "carins_cert_no",
    "carins_vehicle_id",
    "carins_expires_on",
    "carins_matched_by",
    "vehicle_number",
    "vehicle_number_source",
    "resumed_by_name",
    "cancel_reason",
    "alternative_measure",
    "temperature_diff",
    "systolic_diff",
    "diastolic_diff",
    "first_manager_judgment",
    "first_manager_judgment_reason",
    "first_manager_judgment_by_name",
    "first_manager_judged_at",
    "manager_judged_at",
    "bp_measured_at",
    "bp_source",
    "identity_has_face_photo",
    "identity_has_clip",
    "blow_has_video",
    "parent_record_id",
    "interrupt_close_reason",
    "interrupt_closed_by_name",
    "interrupt_closed_at",
    "vehicle_number_typed",
];

/// 日本語の見出し ([`CSV_HEADER`] と同じ順。alc-app の `TENKO_CSV_HEADER_JA` の写し。括弧は自動点呼の告示の記録事項の項目)
pub const CSV_HEADER_JA: [&str; 62] = [
    "記録ID",
    "乗務員 (業務前 要件20・23 のロ / 業務後 要件11・14 のロ)",
    "点呼種別",
    "区分 (業務前 要件20・23 のホ / 業務後 要件11・14 のホ)",
    "状態",
    "責任者 (運行管理者) (業務前 要件20・23 のイ / 業務後 要件11・14 のイ)",
    "開始日時 (業務前 要件20・23 のニ / 業務後 要件11・14 のニ)",
    "完了日時 (業務前 要件20・23 のニ / 業務後 要件11・14 のニ)",
    "実施場所 (業務前 要件20・23 のリ / 業務後 要件11・14 のル)",
    "アルコール判定 (業務前 要件20・23 のヘ / 業務後 要件11・14 のヘ)",
    "アルコール値 (mg/L) (業務前 要件20・23 のヘ / 業務後 要件11・14 のヘ)",
    "測定時の顔写真 (業務前 要件20・23 のト / 業務後 要件11・14 のト)",
    "体温 (業務前 要件20・23 のヌ)",
    "最高血圧 (業務前 要件20・23 のヌ)",
    "最低血圧 (業務前 要件20・23 のヌ)",
    "脈拍",
    "指示事項 (業務前 要件20・23 のカ)",
    "指示事項の確認日時 (業務前 要件20・23 のカ)",
    "運行の状況 (車両・道路) (業務後 要件11・14 のリ)",
    "交替する運転者への通告 (業務後 要件11・14 のヌ)",
    "運行後報告 特記事項なし (業務後 要件11・14 のリ・ヌ)",
    "自己申告 疾病 (業務前 要件20・23 のル)",
    "自己申告 疲労 (業務前 要件20・23 のル)",
    "自己申告 睡眠不足 (業務前 要件20・23 のル)",
    "安全判定 (業務前 要件20・23 のヨ)",
    "安全判定の不合格項目 (業務前 要件20・23 のヨ)",
    "運行管理者の判定",
    "判定の理由 (業務前 要件20・23 のタ)",
    "判定した運行管理者",
    "日常点検 (業務前 要件20・23 のヲ)",
    "中断日時 (業務前 要件20・23 のヨ)",
    "再開日時 (業務前 要件20・23 のヨ)",
    "再開の理由 (業務前 要件20・23 のヨ)",
    "記録日時",
    "記録のハッシュ",
    "車検証番号",
    "車検証の車両ID",
    "車検証の有効期限",
    "車検証の照合方法",
    "車番 (業務前 要件20・23 のハ / 業務後 要件11・14 のハ)",
    "車番の取得元 (業務前 要件20・23 のハ / 業務後 要件11・14 のハ)",
    "再開を判断した運行管理者 (業務前 要件20・23 のヨ)",
    "中止・取消の理由 (業務前 要件20・23 のタ)",
    "代わりの措置 (業務前 要件20・23 のタ)",
    "体温の平時との差 (業務前 要件20・23 のヌ)",
    "最高血圧の平時との差 (業務前 要件20・23 のヌ)",
    "最低血圧の平時との差 (業務前 要件20・23 のヌ)",
    "最初の判定",
    "最初の判定の理由",
    "最初に判定した運行管理者",
    "最初の判定日時",
    "判定日時",
    "血圧の測定日時",
    "血圧の測り方",
    "本人確認の写真 (業務前 要件20・23 のト / 業務後 要件11・14 のト)",
    "本人確認の録画 (業務前 要件20・23 のチ / 業務後 要件11・14 のチ)",
    "吹きかけの録画 (業務前 要件20・23 のチ / 業務後 要件11・14 のチ)",
    "親の点呼の記録ID",
    "中断で終了の理由 (業務前 要件20・23 のタ)",
    "中断で終了した運行管理者 (業務前 要件20・23 のタ)",
    "中断で終了した時刻 (業務前 要件20・23 のタ)",
    "乗務員が入力した車両番号",
];

/// 「中断で終了」した時刻 (record_data の UTC の RFC 3339 の文字列)。無い・読めなければ None
pub fn interrupt_closed_at(record_data: &serde_json::Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&record_data_str(record_data, "interrupt_closed_at"))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// 記録 1 件の CSV の行
pub fn csv_row(r: &TenkoRecord, f: CsvFormat) -> Vec<String> {
    let [illness, fatigue, sleep] = declaration(r.self_declaration.as_ref());
    let (judgment_status, judgment_items) = judgment(r.safety_judgment.as_ref());
    let judgment_items = match f {
        CsvFormat::Default => judgment_items,
        CsvFormat::Ja => judgment_items
            .split(';')
            .map(|i| ja::lookup(i.to_string(), ja::FAILED_ITEM))
            .collect::<Vec<_>>()
            .join(";"),
    };
    let (bp_at, bp_from) = bp_source(r);
    let cancel_reason = record_data_str(&r.record_data, "cancel_reason");
    let closed_at = interrupt_closed_at(&r.record_data);
    let alcohol_result = r.alcohol_result.clone().unwrap_or_default();
    vec![
        r.id.to_string(),
        r.employee_name.clone(),
        f.label(r.tenko_type.clone(), ja::TENKO_TYPE),
        csv_tenko_method(&r.tenko_method, r.manager_judgment_method.as_deref()).to_string(),
        match f {
            CsvFormat::Default => r.status.clone(),
            CsvFormat::Ja if closed_at.is_some() => ja::INTERRUPT_CLOSED.to_string(),
            CsvFormat::Ja => ja::status(r.status.clone(), &cancel_reason),
        },
        r.responsible_manager_name.clone().unwrap_or_default(),
        time(r.started_at),
        time(r.completed_at),
        r.location.clone().unwrap_or_default(),
        match f {
            CsvFormat::Default => alcohol_result,
            CsvFormat::Ja => ja::alcohol(alcohol_result, r.alcohol_value),
        },
        opt(r.alcohol_value),
        f.flag(Some(r.alcohol_has_face_photo)),
        opt(r.temperature),
        opt(r.systolic),
        opt(r.diastolic),
        opt(r.pulse),
        r.instruction.clone().unwrap_or_default(),
        time(r.instruction_confirmed_at),
        r.report_vehicle_road_status.clone().unwrap_or_default(),
        r.report_driver_alternation.clone().unwrap_or_default(),
        f.flag(r.report_no_report),
        f.flag(illness),
        f.flag(fatigue),
        f.flag(sleep),
        f.label(judgment_status, ja::SAFETY),
        judgment_items,
        f.label(r.manager_judgment.clone().unwrap_or_default(), ja::OK_NG),
        r.manager_judgment_reason.clone().unwrap_or_default(),
        r.manager_judgment_by_name.clone().unwrap_or_default(),
        f.label(inspection(r.daily_inspection.as_ref()), ja::OK_NG),
        time(r.interrupted_at),
        time(r.resumed_at),
        r.resume_reason.clone().unwrap_or_default(),
        time(Some(r.recorded_at)),
        r.record_hash.clone(),
        record_data_str(&r.record_data, "carins_cert_no"),
        record_data_str(&r.record_data, "carins_vehicle_id"),
        record_data_str(&r.record_data, "carins_expires_on"),
        f.label(
            record_data_str(&r.record_data, "carins_matched_by"),
            ja::MATCHED_BY,
        ),
        record_data_str(&r.record_data, "vehicle_number"),
        f.label(
            record_data_str(&r.record_data, "vehicle_number_source"),
            ja::VEHICLE_SOURCE,
        ),
        record_data_str(&r.record_data, "resumed_by_name"),
        cancel_reason,
        // 代替措置は判定の表の最新の行にあればそれ、無ければ記録時の値 (取り消しの本文に付いたもの)
        r.judgment_alternative_measure
            .clone()
            .unwrap_or_else(|| record_data_str(&r.record_data, "alternative_measure")),
        diff(r.safety_judgment.as_ref(), "temperature_diff"),
        diff(r.safety_judgment.as_ref(), "systolic_diff"),
        diff(r.safety_judgment.as_ref(), "diastolic_diff"),
        f.label(r.first_judgment.clone().unwrap_or_default(), ja::OK_NG),
        r.first_judgment_reason.clone().unwrap_or_default(),
        r.first_judgment_by_name.clone().unwrap_or_default(),
        time(r.first_judged_at),
        time(r.latest_judged_at),
        time(bp_at),
        bp_from.to_string(),
        f.flag(Some(r.identity_has_face_photo)),
        f.flag(Some(r.identity_has_clip)),
        f.flag(Some(r.blow_has_video)),
        opt(r.parent_record_id),
        record_data_str(&r.record_data, "interrupt_close_reason"),
        record_data_str(&r.record_data, "interrupt_closed_by_name"),
        time(closed_at),
        record_data_str(&r.record_data, "vehicle_number_typed"),
    ]
}

/// 記録の CSV (見出し + 行、BOM 付き)。csv の writer はメモリの Vec に書くので失敗しない
pub fn render_csv(records: &[TenkoRecord], f: CsvFormat) -> Vec<u8> {
    let mut wtr = csv::Writer::from_writer(vec![]);
    wtr.write_record(match f {
        CsvFormat::Default => CSV_HEADER,
        CsvFormat::Ja => CSV_HEADER_JA,
    })
    .expect("csv to memory");
    for r in records {
        wtr.write_record(csv_row(r, f)).expect("csv to memory");
    }
    with_bom(wtr.into_inner().expect("csv to memory"))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tenko/records", get(list_handler))
        .route("/tenko/records/csv", get(csv_handler))
}

async fn list_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Query(filter): Query<RecordFilter>,
) -> Result<Json<RecordsResponse>, StatusCode> {
    let (page, per_page, offset) = paging(filter.page, filter.per_page);
    let mut pg = state.pg.lock().await;
    let (total, records) = list(&mut pg, tenant_id, dev.get(), filter, per_page, offset)
        .await
        .map_err(|e| state.db_fail("record list", &e))?;
    Ok(Json(RecordsResponse {
        records,
        total,
        page,
        per_page,
    }))
}

async fn csv_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Query(filter): Query<RecordFilter>,
    Query(format): Query<FormatQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    let mut pg = state.pg.lock().await;
    let records = list_for_csv(&mut pg, tenant_id, dev.get(), filter)
        .await
        .map_err(|e| state.db_fail("record csv", &e))?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"tenko_records.csv\"",
            ),
        ],
        render_csv(&records, CsvFormat::from_query(format.format.as_deref())),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn csv_method_reads_in_person_only_for_it() {
        assert_eq!(csv_tenko_method("IT点呼", Some("in_person")), "対面点呼");
        assert_eq!(csv_tenko_method("IT点呼", Some("it")), "IT点呼");
        assert_eq!(csv_tenko_method("IT点呼", None), "IT点呼");
        assert_eq!(csv_tenko_method("自動点呼", Some("in_person")), "自動点呼");
    }

    #[test]
    fn csv_helpers_match_rust() {
        assert_eq!(
            declaration(Some(&json!({ "illness": true, "fatigue": false }))),
            [Some(true), Some(false), None]
        );
        assert_eq!(declaration(None), [None, None, None]);
        assert_eq!(
            judgment(Some(
                &json!({ "status": "fail", "failed_items": ["a", 1, "b"] })
            )),
            ("fail".to_string(), "a;b".to_string())
        );
        assert_eq!(judgment(Some(&json!({}))), (String::new(), String::new()));
        assert_eq!(judgment(None), (String::new(), String::new()));
        assert_eq!(inspection(Some(&json!({ "tires": "ng" }))), "ng");
        assert_eq!(inspection(Some(&json!({ "tires": "ok" }))), "ok");
        assert_eq!(inspection(None), "");
        assert_eq!(record_data_str(&json!({ "k": "v", "n": 1 }), "k"), "v");
        assert_eq!(record_data_str(&json!({ "n": 1 }), "n"), "");
        assert_eq!(
            time(interrupt_closed_at(
                &json!({ "interrupt_closed_at": "2026-12-16T01:02:03.456Z" })
            )),
            "2026-12-16T10:02:03.456+09:00"
        );
        assert_eq!(
            interrupt_closed_at(&json!({ "interrupt_closed_at": "昨日" })),
            None
        );
        assert_eq!(interrupt_closed_at(&json!({})), None);
    }

    #[test]
    fn csv_format_ja_labels() {
        use CsvFormat::{Default as D, Ja};
        assert_eq!(CsvFormat::from_query(Some("ja")), Ja);
        assert_eq!(CsvFormat::from_query(Some("en")), D);
        assert_eq!(CsvFormat::from_query(None), D);
        let t = "2026-12-14T03:25:51.5Z".parse::<DateTime<Utc>>().ok();
        assert_eq!(time(t), "2026-12-14T12:25:51.500+09:00");
        assert_eq!(time(None), "");
        assert_eq!(
            [
                D.flag(Some(true)),
                Ja.flag(Some(true)),
                Ja.flag(Some(false)),
                Ja.flag(None)
            ],
            ["true", "あり", "なし", ""]
        );
        assert_eq!(Ja.label("pre_operation".into(), ja::TENKO_TYPE), "業務前");
        assert_eq!(Ja.label("other".into(), ja::TENKO_TYPE), "other");
        assert_eq!(
            D.label("pre_operation".into(), ja::TENKO_TYPE),
            "pre_operation"
        );
        assert_eq!(ja::status("completed".into(), ""), "完了");
        assert_eq!(ja::status("cancelled".into(), "アルコール検知"), "中止");
        assert_eq!(ja::status("cancelled".into(), "体調不良"), "取消");
        assert_eq!(
            [
                ja::alcohol("normal".into(), Some(0.05)),
                ja::alcohol("pass".into(), None),
                ja::alcohol("over".into(), Some(0.2)),
                ja::alcohol("error".into(), None),
                ja::alcohol("x".into(), None),
            ],
            ["検知", "正常", "検知", "測定エラー", "x"]
        );
    }
}
