//! 止まった点呼の自動取消 (Refs ippoan/alc-app#676) を実 DB で通す。接続は本番の worker と同じ実行用ロール
//! `alc_api_rt` (RLS が効く)。テナントの横断は alc-migrations 264 の `list_tenko_stale_tenants(int)`。

mod support;

use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use alc_worker_db::PgClient;
use futures_util::future::BoxFuture;
use futures_util::lock::Mutex;
use serde_json::{json, Value};
use support::{
    admin, broken_client, client_as, employee, notify_group, notify_member, rt_client, session,
    tenant, FakeMailer, READ_ONLY_ROLE,
};
use tenko::deliver::{HttpResult, Sender, Sleeper, WebhookHttp};
use tenko::mail::{SharedMailer, GROUP};
use tenko::stale::{tenants, CANCEL_REASON, STALE_MINUTES};
use uuid::Uuid;

/// webhook の外向きの HTTP の偽物 (送った本文を控え、200 を返す)
#[derive(Default)]
struct FakeHttp {
    sent: StdMutex<Vec<Value>>,
}

impl WebhookHttp for FakeHttp {
    fn post<'a>(
        &'a self,
        _url: &'a str,
        _headers: Vec<(&'static str, String)>,
        body: String,
    ) -> BoxFuture<'a, HttpResult> {
        self.sent
            .lock()
            .unwrap()
            .push(serde_json::from_str(&body).unwrap());
        Box::pin(async { Ok((200, "ok".into())) })
    }
}

impl FakeHttp {
    fn sent_for(&self, t: Uuid) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p["tenant_id"] == json!(t))
            .cloned()
            .collect()
    }
}

struct NoSleep;

impl Sleeper for NoSleep {
    fn sleep(&self, _secs: u64) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// 送り手の偽物を付けて取消を 1 回まわす (送り先の無いテナントは何も送らない)
async fn run(pg: Arc<Mutex<PgClient>>, log: tenko::LogSink) -> u64 {
    run_with(pg, Arc::default(), Arc::default(), log).await
}

async fn run_with(
    pg: Arc<Mutex<PgClient>>,
    http: Arc<FakeHttp>,
    mailer: Arc<FakeMailer>,
    log: tenko::LogSink,
) -> u64 {
    let sender = Sender {
        http,
        sleeper: Arc::new(NoSleep),
    };
    let mailer: SharedMailer = mailer;
    tenko::stale::run(pg, sender, Some(mailer), log).await
}

/// `run` は全テナント (ほかのテストの binary が作った止まった点呼も) を回るので、ほかのテナントのメールの見送りの
/// ログが混ざりうる。それ以外のログが無いこと
fn only_mail_skips(logs: &Logs) -> bool {
    logs.lock()
        .unwrap()
        .iter()
        .all(|l| l.starts_with("tenko: anomaly mail skipped: no "))
}

type Logs = Arc<StdMutex<Vec<String>>>;

fn sink(logs: &Logs) -> tenko::LogSink {
    let l = logs.clone();
    Arc::new(move |m: &str| l.lock().unwrap().push(m.to_owned()))
}

/// `run` は全テナントを回るので、このファイルのテストは 1 本ずつ流す
fn serial() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 途中のセッションを 1 件作り、最後の動きを `ago` (SQL の interval) 前にする
async fn stale(t: Uuid, emp: Uuid, status: &str, is_dev: bool, ago: &str) -> Uuid {
    let id = session(t, emp, "自動点呼", status, is_dev, None).await;
    admin()
        .await
        .execute(
            &format!(
                "UPDATE alc_api.tenko_sessions SET updated_at = now() - interval '{ago}' WHERE id = $1"
            ),
            &[&id],
        )
        .await
        .unwrap();
    id
}

/// そのセッションを消費した予定 (予定の時刻は 3 時間前)。`notified` は予定超過の通知済みの印
async fn consumed_by(t: Uuid, emp: Uuid, session: Uuid, notified: bool) {
    consumed_by_flag(t, emp, session, notified, true).await;
}

/// 同上。`notify` は予定超過を通知する印 (migration 266)
async fn consumed_by_flag(t: Uuid, emp: Uuid, session: Uuid, notified: bool, notify: bool) {
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.tenko_schedules \
             (tenant_id, employee_id, tenko_type, responsible_manager_name, scheduled_at, consumed, \
              consumed_by_session_id, overdue_notified_at, overdue_notify) \
             VALUES ($1, $2, 'post_operation', 'm', now() - interval '3 hours', TRUE, $3, \
                     CASE WHEN $4 THEN now() END, $5)",
            &[&t, &emp, &session, &notified, &notify],
        )
        .await
        .unwrap();
}

/// (status, cancel_reason, completed_at が在るか)
async fn state(id: Uuid) -> (String, Option<String>, bool) {
    let r = admin()
        .await
        .query_one(
            "SELECT status, cancel_reason, completed_at IS NOT NULL FROM alc_api.tenko_sessions WHERE id = $1",
            &[&id],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2))
}

fn cancelled() -> (String, Option<String>, bool) {
    ("cancelled".into(), Some(CANCEL_REASON.into()), true)
}

fn kept(status: &str) -> (String, Option<String>, bool) {
    (status.into(), None, false)
}

/// 最後の動きから 60 分を過ぎた途中の点呼だけを取消にする (dev の行も・別のテナントも)。59 分前・中断中・判定待ち・
/// 完了は触らない。消費した予定が未通知なら触らない (予定超過の通知が先)、通知済みなら取消す。2 回目は何もしない
#[tokio::test]
async fn stale_sessions_are_cancelled() {
    let _serial = serial().lock().await;
    assert_eq!(STALE_MINUTES, 60);
    let t = tenant().await;
    let emp = employee(t, "放置 一郎").await;
    let old = stale(t, emp, "identity_verified", false, "61 minutes").await;
    let fresh = stale(t, emp, "identity_verified", false, "59 minutes").await;
    let interrupted = stale(t, emp, "interrupted", false, "2 hours").await;
    let pending = stale(t, emp, "judgment_pending", false, "2 hours").await;
    let completed = stale(t, emp, "completed", false, "2 hours").await;
    let unnotified = stale(t, emp, "medical_pending", false, "2 hours").await;
    consumed_by(t, emp, unnotified, false).await;
    let notified = stale(t, emp, "medical_pending", false, "2 hours").await;
    consumed_by(t, emp, notified, true).await;
    let dev = stale(t, emp, "identity_verified", true, "2 hours").await;
    let other = tenant().await;
    let oemp = employee(other, "別 二郎").await;
    let other_old = stale(other, oemp, "self_declaration_pending", false, "3 hours").await;
    // 止まった点呼の無いテナントは引かない
    let quiet = tenant().await;
    let qemp = employee(quiet, "静か 三郎").await;
    stale(quiet, qemp, "identity_verified", false, "10 minutes").await;

    let mut pg = rt_client().await;
    let listed = tenants(&mut pg).await.unwrap();
    assert!(listed.contains(&t));
    assert!(listed.contains(&other));
    assert!(!listed.contains(&quiet));

    let pg = Arc::new(Mutex::new(pg));
    let logs: Logs = Arc::default();
    // ほかのテストの残りの行も数えうるので下限だけ
    assert!(run(pg.clone(), sink(&logs)).await >= 4);
    for id in [old, notified, dev, other_old] {
        assert_eq!(state(id).await, cancelled());
    }
    assert_eq!(state(fresh).await, kept("identity_verified"));
    assert_eq!(state(interrupted).await, kept("interrupted"));
    assert_eq!(state(pending).await, kept("judgment_pending"));
    assert_eq!(state(unnotified).await, kept("medical_pending"));
    // 完了は completed_at を入れていない行のまま (触らない)
    assert_eq!(state(completed).await, kept("completed"));
    assert!(only_mail_skips(&logs));

    // 2 回目: 取消した行はもう引かない
    let listed = tenants(&mut *pg.lock().await).await.unwrap();
    assert!(!listed.contains(&other));
    run(pg, sink(&logs)).await;
    assert_eq!(state(fresh).await, kept("identity_verified"));
    assert!(only_mail_skips(&logs));
}

/// テナントを引けない → 固定の語でログに出して 0。取消せない (更新の権限が無い) → ログに出して次のテナントへ
#[tokio::test]
async fn db_failures_are_logged() {
    let _serial = serial().lock().await;
    let t = tenant().await;
    let emp = employee(t, "権限 四郎").await;
    let old = stale(t, emp, "identity_verified", false, "2 hours").await;

    let logs: Logs = Arc::default();
    let broken = Arc::new(Mutex::new(broken_client().await));
    assert_eq!(run(broken, sink(&logs)).await, 0);
    assert!(logs.lock().unwrap()[0].starts_with("tenko: stale tenants failed: db ("));

    // 読み取り専用のロール: 関数は呼べる (このテストで付ける) が、セッションを更新できない
    admin()
        .await
        .batch_execute(&format!(
            "GRANT EXECUTE ON FUNCTION alc_api.list_tenko_stale_tenants(int) TO {READ_ONLY_ROLE}"
        ))
        .await
        .unwrap();
    let ro = Arc::new(Mutex::new(client_as(READ_ONLY_ROLE).await));
    assert_eq!(run(ro, sink(&logs)).await, 0);
    let logs = logs.lock().unwrap().clone();
    assert!(logs
        .iter()
        .any(|l| l.starts_with("tenko: stale cancel failed: db (")));
    for l in &logs {
        assert!(!l.contains(&t.to_string()), "{l}");
    }
    assert_eq!(state(old).await, kept("identity_verified"));
}

/// 予定超過を通知しない予定 (`overdue_notify` が false。migration 266) を消費して止まった点呼は、通知を待たずに取消す
/// (通知されないので待つと永久に残る)。テナントを拾う関数も同じ条件 (このテナントの止まった点呼はその 1 件だけ)
#[tokio::test]
async fn stale_session_of_unnotified_schedule_is_cancelled() {
    let _serial = serial().lock().await;
    let t = tenant().await;
    let emp = employee(t, "印無し 五郎").await;
    let off = stale(t, emp, "medical_pending", false, "2 hours").await;
    consumed_by_flag(t, emp, off, false, false).await;

    let mut pg = rt_client().await;
    assert!(tenants(&mut pg).await.unwrap().contains(&t));
    let logs: Logs = Arc::default();
    assert!(run(Arc::new(Mutex::new(pg)), sink(&logs)).await >= 1);
    assert_eq!(state(off).await, cancelled());
    assert!(only_mail_skips(&logs));
}

/// 取消した本番の点呼ごとに `tenko_cancelled` を、グループ「点呼の異常」へのメールと webhook で 1 回ずつ送る
/// (取消の理由・乗務員・運行管理者を載せる)。dev の行の取消は送らない。2 回目は何も送らない
#[tokio::test]
async fn cancelled_sessions_are_mailed_and_webhooked() {
    let _serial = serial().lock().await;
    let t = tenant().await;
    let emp = employee(t, "取消 六郎").await;
    let live = stale(t, emp, "identity_verified", false, "2 hours").await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.tenko_sessions SET responsible_manager_name = '運行 管理者' WHERE id = $1",
            &[&live],
        )
        .await
        .unwrap();
    let dev = stale(t, emp, "identity_verified", true, "2 hours").await;
    let g = notify_group(t, GROUP).await;
    let to = format!("kanri-{t}@example.invalid");
    notify_member(t, g, Some(&to), true).await;
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.webhook_configs (tenant_id, event_type, url, enabled) \
             VALUES ($1, 'tenko_cancelled', 'https://hooks.example.invalid/x', TRUE)",
            &[&t],
        )
        .await
        .unwrap();

    let pg = Arc::new(Mutex::new(rt_client().await));
    let (http, mailer) = (
        Arc::new(FakeHttp::default()),
        Arc::new(FakeMailer::default()),
    );
    let logs: Logs = Arc::default();
    assert!(run_with(pg.clone(), http.clone(), mailer.clone(), sink(&logs)).await >= 2);
    assert_eq!(state(live).await, cancelled());
    assert_eq!(state(dev).await, cancelled());

    let mails = mailer.sent_to(&to);
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].subject, "【点呼の異常】点呼が取り消されました");
    assert!(mails[0].body.contains("乗務員: 取消 六郎\n"));
    assert!(mails[0].body.contains("点呼の種類: 乗務前\n"));
    assert!(mails[0]
        .body
        .contains(&format!("取消の理由: {CANCEL_REASON}\n")));
    assert!(mails[0].body.contains("運行管理者: 運行 管理者\n"));

    let sent = http.sent_for(t);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["event"], "tenko_cancelled");
    assert!(sent[0]["timestamp"].as_str().unwrap().ends_with('Z'));
    assert_eq!(sent[0]["data"]["session_id"], json!(live));
    assert_eq!(sent[0]["data"]["employee_id"], json!(emp));
    assert_eq!(sent[0]["data"]["employee_name"], "取消 六郎");
    assert_eq!(sent[0]["data"]["tenko_type"], "pre_operation");
    assert_eq!(sent[0]["data"]["responsible_manager_name"], "運行 管理者");
    assert_eq!(sent[0]["data"]["cancel_reason"], CANCEL_REASON);
    assert!(sent[0].get("mail").is_none());
    assert!(only_mail_skips(&logs));
    for l in logs.lock().unwrap().iter() {
        assert!(!l.contains(&t.to_string()), "{l}");
    }

    // 2 回目: 取消した行はもう送らない
    run_with(pg, http.clone(), mailer.clone(), sink(&logs)).await;
    assert_eq!(mailer.sent_to(&to).len(), 1);
    assert_eq!(http.sent_for(t).len(), 1);
}
