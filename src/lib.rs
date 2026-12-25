//! 点呼 (tenko) の Worker `alc-tenko` (Refs ippoan/rust-alc-api#680)。crates/tenko の口
//! (`router`、axum) を workers-rs (`http` / `axum` feature) に載せる。型は ippoan/alc-people-worker と同じ。
//! DB への経路 (staging = Workers VPC の先の PgBouncer、本番 = Hyperdrive) は [`db::connect`] の 1 か所で出し分ける。
//! 定時実行 (`scheduled`、Cron Trigger は本番だけ) は予定超過の確認 (crates/tenko の `overdue`、W7c) と止まった点呼の自動取消
//! (`stale`)・IT点呼 の判定待ちの毎朝のまとめ (`it_pending`)・未登録の番号の着信の平日の朝のまとめ (`phone_digest`)。点呼のメールは種類で「点呼の異常」・「IT点呼通知」・「通常点呼通知」・「機器故障」のグループへ (`mail`)。
//!
//! **この Worker は呼び手を認証しない。** 本番・staging とも workers.dev を開けず (`workers_dev` / `preview_urls` = false、
//! `routes` を持たない)、入口は auth-worker からの Service Binding だけ (wrangler.toml と scripts/check-exposure.sh が保証する)。

// worker 本体は wasm32 専用。native の `cargo build` / `clippy` / `test` (workspace の root で打つもの) では空の crate にして、
// crates/tenko だけを検査させる
#![cfg(target_arch = "wasm32")]

mod db;
mod lineworks;
mod mail;
mod r2;
mod tcp;
mod webhook;

use std::sync::Arc;

use alc_worker_db::PgClient;
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode};
use futures_util::future::join;
use futures_util::lock::Mutex;
use tenko::deliver::{deliver_all, Outbox, Sender};
use tenko::mail::{notify_all, SharedMailer};
use tenko::{it_pending, overdue, phone_digest, sheet_runs, stale};
use tenko::{router, AppState, LogSink};
use tower_service::Service;
use worker::{
    console_error, console_log, event, Context, Env, HttpRequest, Result, ScheduleContext,
    ScheduledEvent, WorkerVersionMetadata,
};

/// 点呼の異常のメールの `send_email` の binding (wrangler.toml の `[[send_email]]`。トップと staging の両方に在る) と、
/// 差出人の変数。どちらかが無ければメールは送らない (ほかは動く。Refs ippoan/alc-app#676)
const ANOMALY_EMAIL_BINDING: &str = "ANOMALY_EMAIL";
const NOTIFY_EMAIL_FROM_VAR: &str = "NOTIFY_EMAIL_FROM";

/// 点呼の届出の申請データの R2 の binding (wrangler.toml の `[[r2_buckets]]`。トップと staging で別の bucket)。
/// 無ければ (ローカルなど) その 3 口だけ 503 (ほかは動く)
const TENKO_FILINGS_R2_BINDING: &str = "TENKO_FILINGS_R2";

/// 携帯への着信の番号から社員を引く Service Binding (wrangler.toml の `[[services]]`。トップと staging で別の Worker)
const ALC_LINEWORKS_BINDING: &str = "ALC_LINEWORKS";

/// 送り手を作る。binding が無い・差出人が未設定なら `None`
fn anomaly_mailer(env: &Env) -> Option<SharedMailer> {
    let binding = env.send_email(ANOMALY_EMAIL_BINDING).ok()?;
    let from = env.var(NOTIFY_EMAIL_FROM_VAR).ok()?.to_string();
    if from.is_empty() {
        return None;
    }
    Some(Arc::new(mail::EmailSender::new(binding, from)))
}

fn log_sink() -> LogSink {
    Arc::new(|message| console_error!("{message}"))
}

fn error_response(status: StatusCode, code: &str) -> Response<Body> {
    let mut resp = Response::new(Body::from(format!(r#"{{"error":"{code}"}}"#)));
    *resp.status_mut() = status;
    resp
}

/// 口と定時実行で同じ組み立て
fn app_state(env: &Env, pg: Arc<Mutex<PgClient>>, outbox: Outbox) -> AppState {
    AppState {
        pg,
        log: log_sink(),
        // wasm32 で chrono の Utc::now() は使えない (時計を持たない) ので、Date.now() を渡す
        clock: Arc::new(|| worker::Date::now().as_millis() as i64),
        outbox,
        files: env
            .bucket(TENKO_FILINGS_R2_BINDING)
            .ok()
            .map(|b| Arc::new(r2::R2Store::new(b)) as tenko::filing_archives::SharedStore),
        phone_owners: env.service(ALC_LINEWORKS_BINDING).ok().map(|f| {
            Arc::new(lineworks::LineworksBinding::new(f)) as tenko::phone_calls::SharedPhoneOwners
        }),
    }
}

#[event(fetch)]
async fn fetch(req: HttpRequest, env: Env, ctx: Context) -> Result<Response<Body>> {
    // 全リクエストで routing の前に繋ぐ (ippoan/alc-people-worker と同じ)
    let pg = match db::connect(&env).await {
        Ok(c) => c,
        Err(db::ConnectError::NotConfigured) => {
            console_error!("tenko: {}", db::ConnectError::NotConfigured);
            return Ok(error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "database_not_configured",
            ));
        }
        Err(e) => {
            console_error!("tenko: {e}");
            return Ok(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ));
        }
    };
    let pg = Arc::new(Mutex::new(pg));
    let outbox = Outbox::default();
    let state = app_state(&env, pg.clone(), outbox.clone());
    let mut resp = match router().with_state(state).call(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    // 点呼の節目の webhook は応答の後で送り切る (fire-and-forget の spawn はしない。rust は tokio::spawn だった)。
    // 中断・日常点検の NG は、同じ控えから notify のグループ「点呼の異常」へのメールも並べて送る (webhook の再送の待ちに
    // メールを後ろへ並べない。pg の lock はそれぞれ DB を読み書きする間だけ持つ)
    let events = outbox.take();
    if !events.is_empty() {
        let sender = Sender {
            http: Arc::new(webhook::WorkerHttp),
            sleeper: Arc::new(webhook::WorkerSleeper),
        };
        let mailer = anomaly_mailer(&env);
        let log = log_sink();
        ctx.wait_until(async move {
            let mails = notify_all(&pg, mailer.as_ref(), &log, &events);
            join(
                mails,
                deliver_all(pg.clone(), sender, log.clone(), events.clone()),
            )
            .await;
        });
    }
    // どの版が応えたかを応答ヘッダーで分かるようにする。binding が取れなければ何も付けない
    if let Ok(meta) = env.get_binding::<WorkerVersionMetadata>("CF_VERSION_METADATA") {
        if let Ok(v) = HeaderValue::from_str(&meta.id()) {
            resp.headers_mut().insert("x-worker-version", v);
        }
        let tag = meta.tag();
        if !tag.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&tag) {
                resp.headers_mut().insert("x-worker-tag", v);
            }
        }
    }
    Ok(resp)
}

/// 定時実行 (wrangler.toml の `[triggers]`、本番だけ)。cron の式で分ける:
/// - `it_pending::CRON` (毎朝 06:00 日本時間) — IT点呼 の判定待ちのまとめを notify のグループ「IT点呼通知」へ (crates/tenko の `it_pending::run`)
/// - `phone_digest::CRON` (毎朝 07:00 日本時間。土日祝は送らない) — 未登録の番号の着信のまとめを notify のグループ「着信の名前なし」へ (crates/tenko の `phone_digest::run`)
/// - `sheet_runs::CRON` (毎日 13:00 日本時間。日曜・祝日は送らない) — 点呼簿の振り分けがまだの日・「要確認」の残る日を、グループ「点呼簿の振り分け」へ (crates/tenko の `sheet_runs::run`)
/// - それ以外 (毎時 0 分) — 予定超過の確認 (crates/tenko の `overdue::run`。webhook と、グループ「点呼の異常」へのメール)、
///   その**後に**止まった点呼の自動取消 (crates/tenko の `stale::run`。取消が予定超過の通知を握りつぶさないよう、この順。
///   取消した本番の点呼ごとに `tenko_cancelled` を webhook とグループ「点呼の異常」へのメールで送る)
///
/// 送り終えるまで待つ (rust は Cloud Run の中の 60 秒のループだった)
#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let pg = match db::connect(&env).await {
        Ok(c) => c,
        Err(e) => {
            console_error!("tenko: overdue {e}");
            return;
        }
    };
    if event.cron() == it_pending::CRON {
        let (sent, failed) =
            it_pending::run(Arc::new(Mutex::new(pg)), anomaly_mailer(&env), log_sink()).await;
        console_log!("tenko: it pending mail sent {sent} failed {failed}");
        return;
    }
    if event.cron() == sheet_runs::CRON {
        let state = app_state(&env, Arc::new(Mutex::new(pg)), Outbox::default());
        let sent = sheet_runs::run(&state).await;
        console_log!("tenko: sheet run notice sent {sent}");
        return;
    }
    if event.cron() == phone_digest::CRON {
        let state = app_state(&env, Arc::new(Mutex::new(pg)), Outbox::default());
        let sent = phone_digest::run(&state).await;
        console_log!("tenko: phone digest sent {sent}");
        return;
    }
    let sender = Sender {
        http: Arc::new(webhook::WorkerHttp),
        sleeper: Arc::new(webhook::WorkerSleeper),
    };
    let now = worker::Date::now().as_millis() as i64;
    let pg = Arc::new(Mutex::new(pg));
    overdue::run(
        pg.clone(),
        sender.clone(),
        anomaly_mailer(&env),
        log_sink(),
        now,
    )
    .await;
    let cancelled = stale::run(pg, sender, anomaly_mailer(&env), log_sink()).await;
    console_log!("tenko: stale cancelled {cancelled}");
}
