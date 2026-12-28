//! 点呼 (tenko) の口 (W7a、Refs ippoan/rust-alc-api#680)。rust-alc-api の `crates/alc-tenko` の写しで、
//! path・method・JSON の形・status は rust と同じ (alc-app の管理画面・キオスク・点呼の電話のアプリがそのまま使う)。
//! W7a は読み取りと管理、W7b は webhook の送信、W7c は予定超過の確認 ([`overdue`])。点呼のセッション (`/tenko/sessions*`) は
//! 点呼の記録の入口の一本化で ippoan/alc-measurements-worker へ移した (点呼セッション・点呼記録を書く worker はあちらだけ。
//! Refs ippoan/rust-alc-api#680)。
//!
//! - [`records`] — 点呼の記録の一覧・CSV
//! - [`schedules`] — 点呼の予定 (一覧・作成・一括・1 件・更新・削除・乗務員の未消費の予定)
//! - [`settings`] — 点呼の設定 (予定超過とする分数。テナントに 1 行、行が無ければ 60 分)
//! - [`baselines`] — 健康の基準値
//! - [`failures`] — 機器故障 (一覧・作成・1 件・解決・CSV)
//! - [`webhooks`] — webhook の設定と配信の記録 (送信はしない)
//! - [`dashboard`] — ダッシュボードの件数と予定超過
//! - [`daily_health`] — 日々の健康状態
//! - [`driver_info`] — 乗務員情報 (点呼で見せる 8 つの項目)
//! - [`call`] — 点呼の電話 (番号・乗務員の管理と、アプリからの登録・点呼の位置の記録)
//! - [`deliver`] — webhook の送信 (口は [`deliver::Outbox`] に積み、worker が応答の後に `ctx.wait_until` で送る。W7b)
//! - [`overdue`] — 予定超過の確認 (worker の Cron Trigger が毎時 (0 分) 呼ぶ。通知済みの印を先に付けた予定だけ送る。W7c)
//! - [`filing`] — 点呼の届出・自動点呼機器の認定申請に差し込む値 (事業者ごとに 1 行。admin だけ)
//! - [`filings`] — 点呼の届出の申請の下書きと到達番号 (admin だけ。営業所は点呼の営業所の写し。Refs ippoan/alc-app#676)
//! - [`filing_archives`] — e-Gov で出した点呼の届出の申請データ (zip) の保管 (R2。admin だけ。置き場が無ければ 503)
//! - [`measurement_marks`] — 検知器の測定に人が付ける始業・中間・終業の印と、測定の頃の車両 (運行管理者席の鍵・admin・ログインした運行管理者だけ)
//! - [`phone_call_link`] — 着信の番号の持ち主 (LINE WORKS の人) と社員の結び付け (運行管理者席の鍵と admin だけ)
//! - [`phone_digest`] — 未登録の番号の着信の、平日の朝 7 時のまとめ (worker の Cron Trigger が呼ぶ。土日祝は送らない)
//! - [`sheet_runs`] — 点呼簿 (Excel) の振り分けの日ごとの実行の記録と、13 時の知らせ (worker の Cron Trigger が呼ぶ。日曜・祝日は送らない)
//! - [`offices`] — 点呼の営業所と、運行管理者・車両の所属 (自動点呼の判定で点呼の方法を決める。権限はテナントのヘッダーだけ)
//! - [`companies`] — 点呼の事業者と営業所の振り分け (admin だけ。届出の値・申請済みの控えは事業者ごと。Refs ippoan/alc-app#676)
//! - [`consignments`] — 事業者間遠隔点呼の受委託 (委託の営業所 → 受託の営業所・許可・期間。admin だけ)
//! - [`fire`] — ほかの worker (測定の口) から点呼の節目の webhook を預かる口 (`/internal/webhooks/fire`。`/api` の外)
//! - [`mail`] — 点呼の異常 (中断・日常点検の NG・遅延・IT点呼 の着信) を notify のグループ「点呼の異常」へメールで知らせる (Refs ippoan/alc-app#676)
//! - [`it_pending`] — IT点呼 の判定待ちの毎朝のまとめ (worker の Cron Trigger が 06:00 日本時間に呼ぶ。Refs ippoan/alc-app-s3#352)
//!
//! **点呼の電話のアプリの口 (`/tenko-call/register`・`/tenko-call/tenko`) だけがテナントのヘッダーを要らない** (rust でも公開の口。
//! テナントは点呼用の番号・電話番号から引く)。ほかは `X-Tenant-ID` を要る (auth-worker が付ける。無い・UUID でない → 401。
//! `alc_core_wasm::require_tenant_header`)。dev端末の要求 (`X-Device-Dev: 1`) では transaction の中で `app.device_dev` を
//! 立てる (`tenko_records`・`tenko_schedules`・`equipment_failures`・`webhook_deliveries`・`tenko_sessions` の RLS が
//! dev の行と本番の行を分ける。rust の `TenantConn` と同じ)。
//! DB は `PgClient::tenant_tx` + `query_typed` 系だけ (名前付き prepared statement は使わない)。WHERE に tenant_id も書く
//! (rust は RLS 任せの文もあった)。ログ・エラー応答は固定の語だけ (エラーの文・識別子・名前を載せない)。

pub mod baselines;
pub mod call;
pub mod companies;
pub mod consignments;
pub mod daily_health;
pub mod dashboard;
pub mod deliver;
pub mod driver_info;
pub mod employee_instructions;
pub mod failures;
pub mod filing;
pub mod filing_archives;
pub mod filings;
pub mod fire;
pub mod instruction_history;
pub mod it_pending;
pub mod jp_holiday;
pub mod mail;
pub mod manager_roster;
pub mod manager_short_names;
pub mod measurement_marks;
pub mod models;
pub mod office_short_names;
pub mod offices;
pub mod overdue;
pub mod phone_book;
pub mod phone_call_link;
pub mod phone_calls;
pub mod phone_digest;
pub mod records;
pub mod schedules;
pub mod seat_managers;
pub mod settings;
pub mod sheet_runs;
pub mod stale;
pub mod webhooks;

use std::sync::Arc;

use alc_core_wasm::{require_tenant_header, DeviceDevSlot};
use alc_worker_db::{kind, PgClient, TenantTx};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::Router;
use futures_util::lock::Mutex;

pub type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

/// 今の時刻 (unix ms)。Workers では `Date.now()`、テストは固定の値 (日々の健康状態の既定の日付)
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub pg: Arc<Mutex<PgClient>>,
    pub log: LogSink,
    pub clock: Clock,
    /// 要求の中で積む webhook の控え (worker が応答の後に送る)
    pub outbox: deliver::Outbox,
    /// 点呼の届出の申請データの置き場 (R2 の binding `TENKO_FILINGS_R2`。無ければ [`filing_archives`] の 3 口だけ 503)
    pub files: Option<filing_archives::SharedStore>,
    /// 着信の番号の持ち主を引く口 (Service Binding `ALC_LINEWORKS`。無ければ着信に社員が付かないだけ)
    pub phone_owners: Option<phone_calls::SharedPhoneOwners>,
}

impl AppState {
    /// DB の失敗を固定の語でログに出し、500 にする
    fn db_fail(&self, stage: &str, e: &tokio_postgres::Error) -> StatusCode {
        (self.log)(&format!("tenko: {stage} failed: db ({})", kind(e)));
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

/// dev端末の要求で、transaction の中だけ `app.device_dev` を `'1'` にする文 (固定。値を埋め込まない)。
/// rust の `alc_core::tenant::set_current_tenant` と同じ働き (rust は接続ごと、ここは transaction-local)
pub const SET_DEVICE_DEV: &str = "SELECT set_config('app.device_dev', '1', true)";

/// `dev` なら [`SET_DEVICE_DEV`] を流す (tenant_tx の最初の文。dev でなければ何もしない = 設定は空のまま)
pub async fn set_device_dev(tx: &TenantTx<'_>, dev: bool) -> Result<(), tokio_postgres::Error> {
    if dev {
        tx.execute_typed(SET_DEVICE_DEV, &[]).await?;
    }
    Ok(())
}

/// 要求ごとに空の `DeviceDevSlot` を置く (kit の `require_tenant_header` は、在る slot にだけ dev の印を書く。
/// 共有の 1 つを使い回さない)
pub async fn with_device_dev_slot(mut req: Request, next: Next) -> Response {
    req.extensions_mut().insert(DeviceDevSlot::default());
    next.run(req).await
}

/// 全部の口。rust と同じく `/api` の下 (auth-worker は `/api/...` のまま Service Binding に渡す)。
/// `/internal` の下はほかの worker から Service Binding で届くだけの口 ([`fire`])
pub fn router() -> Router<AppState> {
    // 後に足した route_layer が外側: slot を置く → tenant と dev の印を読む → 口
    let tenant = records::router()
        .merge(schedules::router())
        .merge(settings::router())
        .merge(baselines::router())
        .merge(failures::router())
        .merge(webhooks::router())
        .merge(dashboard::router())
        .merge(daily_health::router())
        .merge(driver_info::router())
        .merge(employee_instructions::router())
        .merge(filing::router())
        .merge(filing_archives::router())
        .merge(filings::router())
        .merge(instruction_history::router())
        .merge(measurement_marks::router())
        .merge(manager_roster::router())
        .merge(manager_short_names::router())
        .merge(office_short_names::router())
        .merge(offices::router())
        .merge(phone_book::router())
        .merge(phone_call_link::router())
        .merge(phone_calls::router())
        .merge(seat_managers::router())
        .merge(sheet_runs::router())
        .merge(companies::router())
        .merge(consignments::router())
        .merge(call::tenant_router())
        .route_layer(middleware::from_fn(require_tenant_header))
        .route_layer(middleware::from_fn(with_device_dev_slot));
    let api = tenant.merge(call::public_router());
    // ほかの worker から Service Binding で届くだけの口 (auth-worker は `/api` の下しか渡さない)
    let internal = fire::router()
        .route_layer(middleware::from_fn(require_tenant_header))
        .route_layer(middleware::from_fn(with_device_dev_slot));
    Router::new().nest("/api", api).nest("/internal", internal)
}
