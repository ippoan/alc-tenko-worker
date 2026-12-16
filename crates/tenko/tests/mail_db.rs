//! 点呼の異常のメール (Refs ippoan/alc-app#676) を実 DB で通す: 宛先の SQL (notify のグループ「点呼の異常」) と、
//! 口 (`/internal/webhooks/fire`) が積んだ控えから中断・日常点検の NG だけを 1 人 1 通ずつ送ること。遠隔点呼への切り替え
//! (`tenko_escalated`) はメールだけで、webhook は送らないこと。
//! 接続は本番の worker と同じ実行用ロール `alc_api_rt` (RLS が効く)。

mod support;

use std::sync::{Arc, Mutex as StdMutex};

use futures_util::future::BoxFuture;
use serde_json::json;
use support::{
    admin, broken_client, call, call_with, client_as, employee, notify_group, notify_member,
    rt_client, session, tenant, FakeMailer, READ_ONLY_ROLE,
};
use tenko::deliver::{deliver_all, Event, HttpResult, Sender, Sleeper, WebhookHttp};
use tenko::mail::{
    notify, notify_all, recipients, Recipients, SharedMailer, FAILURE_GROUP, GROUP, GROUPS,
    NORMAL_GROUP, NOTICE_GROUP,
};
use uuid::Uuid;

type Logs = Arc<StdMutex<Vec<String>>>;

fn sink(logs: &Logs) -> tenko::LogSink {
    let l = logs.clone();
    Arc::new(move |m: &str| l.lock().unwrap().push(m.to_owned()))
}

fn shared(m: &Arc<FakeMailer>) -> SharedMailer {
    m.clone()
}

/// テナントごとに違う宛先 (ほかのテストの行と混ざらない)
fn addr(t: Uuid, who: &str) -> String {
    format!("{who}-{t}@example.invalid")
}

/// 宛先はグループ「点呼の異常」の使える宛先だけ (無効・email 無し・空白・別のグループ・別のテナントは入らない)。
/// 同じ email は 1 つ。グループが無いのと、メンバーが 0 なのを見分ける
#[tokio::test]
async fn recipients_follow_the_group() {
    let t = tenant().await;
    let mut pg = rt_client().await;
    assert_eq!(
        recipients(&mut pg, t, GROUP).await.unwrap(),
        Recipients {
            group_exists: false,
            emails: vec![]
        }
    );
    let g = notify_group(t, GROUP).await;
    assert_eq!(
        recipients(&mut pg, t, GROUP).await.unwrap(),
        Recipients {
            group_exists: true,
            emails: vec![]
        }
    );
    let (a, b) = (addr(t, "a"), addr(t, "b"));
    notify_member(t, g, Some(&b), true).await;
    notify_member(t, g, Some(&a), true).await;
    notify_member(t, g, Some(&a), true).await;
    notify_member(t, g, Some(&addr(t, "off")), false).await;
    notify_member(t, g, None, true).await;
    notify_member(t, g, Some("  "), true).await;
    let alcohol = notify_group(t, "アルコール検知").await;
    notify_member(t, alcohol, Some(&addr(t, "alcohol")), true).await;
    let other = tenant().await;
    let og = notify_group(other, GROUP).await;
    notify_member(other, og, Some(&addr(other, "x")), true).await;

    assert_eq!(
        recipients(&mut pg, t, GROUP).await.unwrap(),
        Recipients {
            group_exists: true,
            emails: vec![a, b]
        }
    );
    // 「IT点呼通知」は別のグループ (作っていなければ無い)
    assert_eq!(
        recipients(&mut pg, t, NOTICE_GROUP).await.unwrap(),
        Recipients {
            group_exists: false,
            emails: vec![]
        }
    );
}

/// 口に渡された中断・日常点検の NG だけを、宛先ごとに 1 通ずつ送る (アルコール検知・運行報告は送らない)。
/// dev端末の要求は積まれないので送らない。ログに宛先・名前・tenant_id を出さない
#[tokio::test]
async fn fired_anomalies_are_mailed_once_per_recipient() {
    let app = support::app().await;
    let t = tenant().await;
    let g = notify_group(t, GROUP).await;
    let (a, b) = (addr(t, "a"), addr(t, "b"));
    notify_member(t, g, Some(&a), true).await;
    notify_member(t, g, Some(&b), true).await;

    let fire = |event_type: &str, data: serde_json::Value| {
        Some(json!({
            "event_type": event_type,
            "payload": {
                "event": event_type,
                "timestamp": "2026-10-28T01:30:00Z",
                "tenant_id": t,
                "data": data,
            }
        }))
    };
    let uri = "/internal/webhooks/fire";
    for (event_type, data) in [
        (
            "tenko_interrupted",
            json!({ "employee_name": "中断 一郎", "tenko_type": "pre_operation", "reason": "体調不良" }),
        ),
        (
            "inspection_ng",
            json!({ "employee_name": "点検 二郎", "inspection": { "brakes": "ng" } }),
        ),
        ("alcohol_detected", json!({ "employee_name": "検知 三郎" })),
        ("report_submitted", json!({})),
    ] {
        let got = call(&app, "POST", uri, Some(t), fire(event_type, data)).await;
        assert_eq!(got.status, 202);
    }
    // dev端末の要求は積まない
    let dev = call_with(
        &app,
        "POST",
        uri,
        Some(t),
        &[("X-Device-Dev", "1")],
        fire("tenko_interrupted", json!({})),
    )
    .await;
    assert_eq!(dev.status, 202);

    let events = app.outbox.take();
    assert_eq!(events.len(), 4);
    let mailer = Arc::new(FakeMailer::default());
    let got = notify_all(&app.pg, Some(&shared(&mailer)), &sink(&app.logs), &events).await;
    assert_eq!(got, (4, 0));
    for to in [&a, &b] {
        let mails = mailer.sent_to(to);
        let subjects: Vec<_> = mails.iter().map(|m| m.subject.as_str()).collect();
        assert_eq!(
            subjects,
            [
                "【点呼の異常】点呼が中断されました",
                "【点呼の異常】日常点検で NG がありました"
            ]
        );
        assert!(mails[0].body.contains("乗務員: 中断 一郎\n"));
        assert!(mails[0]
            .body
            .contains("日時: 2026-10-28 10:30 (日本時間)\n"));
        assert!(mails[0].body.contains("理由: 体調不良\n"));
        assert!(mails[1].body.contains("NG の項目: ブレーキ\n"));
    }
    assert!(app.logs().is_empty());

    // 控えが空・送らない種類だけ → DB に触らない (切れた接続でもログが出ない)
    let broken = Arc::new(futures_util::lock::Mutex::new(broken_client().await));
    let logs: Logs = Arc::default();
    let only_alcohol = [(t, Event::new("alcohol_detected", json!({})))];
    for evs in [&[][..], &only_alcohol[..]] {
        assert_eq!(
            notify_all(&broken, Some(&shared(&mailer)), &sink(&logs), evs).await,
            (0, 0)
        );
    }
    assert!(logs.lock().unwrap().is_empty());
}

/// webhook の外向きの HTTP の偽物 (呼ばれたら控える)
#[derive(Default)]
struct FakeHttp {
    sent: StdMutex<Vec<String>>,
}

impl WebhookHttp for FakeHttp {
    fn post<'a>(
        &'a self,
        _url: &'a str,
        _headers: Vec<(&'static str, String)>,
        body: String,
    ) -> BoxFuture<'a, HttpResult> {
        self.sent.lock().unwrap().push(body);
        Box::pin(async { Ok((200, "ok".into())) })
    }
}

struct NoSleep;

impl Sleeper for NoSleep {
    fn sleep(&self, _secs: u64) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// 測定の口が渡す遠隔点呼への切り替えは、グループ「点呼の異常」の宛先へ 1 人 1 通のメールだけ
/// (webhook は送らない・設定を引きに行かない)。dev端末の要求は積まない
#[tokio::test]
async fn fired_tenko_escalated_is_mailed_not_webhooked() {
    let app = support::app().await;
    let t = tenant().await;
    let g = notify_group(t, GROUP).await;
    let (a, b) = (addr(t, "a"), addr(t, "b"));
    notify_member(t, g, Some(&a), true).await;
    notify_member(t, g, Some(&b), true).await;

    let body = Some(json!({
        "event_type": "tenko_escalated",
        "payload": {
            "event": "tenko_escalated",
            "timestamp": "2026-12-13T22:10:00Z",
            "tenant_id": t,
            "data": {
                "session_id": Uuid::new_v4(),
                "employee_id": Uuid::new_v4(),
                "employee_name": "切替 五郎",
                "tenko_type": "pre_operation",
                "reason": "体温が平時の値の許容幅を超えている",
                "temperature": 37.8,
                "baseline_temperature": 36.4,
            }
        }
    }));
    let uri = "/internal/webhooks/fire";
    assert_eq!(
        call(&app, "POST", uri, Some(t), body.clone()).await.status,
        202
    );
    let dev = call_with(&app, "POST", uri, Some(t), &[("X-Device-Dev", "1")], body).await;
    assert_eq!(dev.status, 202);

    let events = app.outbox.take();
    assert_eq!(events.len(), 1);
    let mailer = Arc::new(FakeMailer::default());
    let got = notify_all(&app.pg, Some(&shared(&mailer)), &sink(&app.logs), &events).await;
    assert_eq!(got, (2, 0));
    for to in [&a, &b] {
        let mails = mailer.sent_to(to);
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].subject, "【点呼の異常】遠隔点呼に切り替えました");
        assert!(mails[0].body.contains("乗務員: 切替 五郎\n"));
        assert!(mails[0].body.contains("点呼の種類: 乗務前\n"));
        assert!(mails[0]
            .body
            .contains("日時: 2026-12-14 07:10 (日本時間)\n"));
        assert!(mails[0]
            .body
            .contains("理由: 体温が平時の値の許容幅を超えている\n"));
        assert!(mails[0].body.contains("体温: 37.8 ℃ (平時の値: 36.4 ℃)\n"));
        assert!(!mails[0].body.contains("血圧"));
    }

    // webhook は送らない: 切れた接続を渡しても設定を引きに行かない (ログが出ない)・HTTP も呼ばない
    let http = Arc::new(FakeHttp::default());
    let logs: Logs = Arc::default();
    deliver_all(
        Arc::new(futures_util::lock::Mutex::new(broken_client().await)),
        Sender {
            http: http.clone(),
            sleeper: Arc::new(NoSleep),
        },
        sink(&logs),
        events,
    )
    .await;
    assert!(http.sent.lock().unwrap().is_empty());
    assert!(logs.lock().unwrap().is_empty());
    assert!(app.logs().is_empty());
}

/// 送らない理由と失敗はログ 1 行 (固定の語)。1 人に送れなくてもほかの宛先へは送る。テナントごとに宛先を引く
#[tokio::test]
async fn skips_and_failures_are_logged() {
    let interrupted = || Event::new("tenko_interrupted", json!({}));
    let mailer = Arc::new(FakeMailer::default());
    let pg = Arc::new(futures_util::lock::Mutex::new(rt_client().await));

    // 送り手が無い
    let t = tenant().await;
    let logs: Logs = Arc::default();
    assert_eq!(
        notify(&pg, None, &sink(&logs), t, &[interrupted()]).await,
        (0, 0)
    );
    // グループが無い・メンバーが 0
    let empty = tenant().await;
    notify_group(empty, GROUP).await;
    let events = [(t, interrupted()), (empty, interrupted())];
    assert_eq!(
        notify_all(&pg, Some(&shared(&mailer)), &sink(&logs), &events).await,
        (0, 0)
    );
    assert_eq!(
        *logs.lock().unwrap(),
        [
            "tenko: anomaly mail skipped: no mailer",
            "tenko: anomaly mail skipped: no group",
            "tenko: anomaly mail skipped: no recipients",
        ]
    );

    // 1 人に送れない → ログ 1 行、ほかの宛先へは送る
    let partly = tenant().await;
    let g = notify_group(partly, GROUP).await;
    let (ok, ng) = (addr(partly, "ok"), addr(partly, "ng"));
    notify_member(partly, g, Some(&ok), true).await;
    notify_member(partly, g, Some(&ng), true).await;
    mailer.fail.lock().unwrap().push(ng.clone());
    let logs: Logs = Arc::default();
    assert_eq!(
        notify(
            &pg,
            Some(&shared(&mailer)),
            &sink(&logs),
            partly,
            &[interrupted()]
        )
        .await,
        (1, 1)
    );
    assert_eq!(mailer.sent_to(&ok).len(), 1);
    assert_eq!(
        *logs.lock().unwrap(),
        ["tenko: anomaly mail send failed: send"]
    );

    // 宛先を引けない (切れた接続・notify の表を読めないロール)
    for client in [broken_client().await, client_as(READ_ONLY_ROLE).await] {
        let logs: Logs = Arc::default();
        let c = Arc::new(futures_util::lock::Mutex::new(client));
        assert_eq!(
            notify(
                &c,
                Some(&shared(&mailer)),
                &sink(&logs),
                partly,
                &[interrupted()]
            )
            .await,
            (0, 0)
        );
        let logs = logs.lock().unwrap().clone();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].starts_with("tenko: anomaly mail failed: db ("));
    }
}

/// webhook の設定を 1 つ作る (superuser で)
async fn webhook_config(t: Uuid, event_type: &str) {
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.webhook_configs (tenant_id, event_type, url, enabled) \
             VALUES ($1, $2, 'https://hooks.example.invalid/x', TRUE)",
            &[&t, &event_type],
        )
        .await
        .unwrap();
}

/// 4 つのグループに 1 人ずつ宛先を入れ、グループの名前 → email を返す
async fn four_groups(t: Uuid) -> Vec<(&'static str, String)> {
    let mut out = vec![];
    for (group, _) in GROUPS {
        let g = notify_group(t, group).await;
        let to = format!("{}-{t}@example.invalid", out.len());
        notify_member(t, g, Some(&to), true).await;
        out.push((group, to));
    }
    out
}

/// 口に渡された点呼の完了・取消・安全運転の判定の不合格・機器故障・IT点呼 の着信が、種類ごとのグループ
/// (4 つ全部) の宛先へ 1 通ずつ届く。payload の一番外の `mail` が false の控えはメールを送らず、webhook は送って
/// 本文から `mail` の鍵を外す
#[tokio::test]
async fn fired_events_reach_all_four_groups_and_mail_false_only_webhooks() {
    let app = support::app().await;
    let t = tenant().await;
    let to = four_groups(t).await;
    for kind in [
        "tenko_completed",
        "tenko_cancelled",
        "safety_judgment_fail",
        "equipment_failure",
    ] {
        webhook_config(t, kind).await;
    }

    let fire = |event_type: &str, data: serde_json::Value, mail: Option<bool>| {
        let mut payload = json!({
            "event": event_type,
            "timestamp": "2026-12-16T00:00:00Z",
            "tenant_id": t,
            "data": data,
        });
        if let Some(m) = mail {
            payload["mail"] = json!(m);
        }
        Some(json!({ "event_type": event_type, "payload": payload }))
    };
    let uri = "/internal/webhooks/fire";
    for (event_type, data, mail) in [
        (
            "tenko_completed",
            json!({ "employee_name": "完了 一郎", "tenko_method": "自動点呼" }),
            None,
        ),
        (
            "tenko_cancelled",
            json!({ "employee_name": "取消 二郎", "cancel_reason": "乗務員の取消" }),
            Some(true),
        ),
        // アルコール検知による中止: 取消はメールを出さない (メールは alcohol_detected の 1 通)
        (
            "tenko_cancelled",
            json!({ "employee_name": "検知 三郎", "cancel_reason": "アルコール検知" }),
            Some(false),
        ),
        (
            "safety_judgment_fail",
            json!({ "employee_name": "判定 四郎", "failed_items": ["temperature"] }),
            None,
        ),
        // 自動で遠隔へ: 不合格はメールを出さない (メールは tenko_escalated の 1 通)
        (
            "safety_judgment_fail",
            json!({ "employee_name": "遠隔 五郎", "failed_items": ["systolic"] }),
            Some(false),
        ),
        (
            "equipment_failure",
            json!({ "session_id": null, "failure_type": "kiosk_offline", "description": "落ちた" }),
            None,
        ),
        (
            "it_tenko_pending",
            json!({ "employee_name": "着信 六郎" }),
            None,
        ),
    ] {
        let got = call(&app, "POST", uri, Some(t), fire(event_type, data, mail)).await;
        assert_eq!(got.status, 202);
    }
    let events = app.outbox.take();
    assert_eq!(events.len(), 7);

    let mailer = Arc::new(FakeMailer::default());
    let got = notify_all(&app.pg, Some(&shared(&mailer)), &sink(&app.logs), &events).await;
    assert_eq!(got, (5, 0));
    let subjects =
        |to: &str| -> Vec<String> { mailer.sent_to(to).into_iter().map(|m| m.subject).collect() };
    let addr_of = |g: &str| to.iter().find(|(x, _)| *x == g).unwrap().1.clone();
    assert_eq!(
        subjects(&addr_of(GROUP)),
        [
            "【点呼の異常】点呼が取り消されました",
            "【点呼の異常】安全運転の判定が不合格になりました",
        ]
    );
    let anomaly = mailer.sent_to(&addr_of(GROUP));
    assert!(anomaly[0].body.contains("乗務員: 取消 二郎\n"));
    assert!(anomaly[1].body.contains("乗務員: 判定 四郎\n"));
    assert_eq!(
        subjects(&addr_of(NOTICE_GROUP)),
        ["【IT点呼通知】IT点呼 の着信がありました (運行管理者の判定待ち)"]
    );
    assert_eq!(
        subjects(&addr_of(NORMAL_GROUP)),
        ["【通常点呼通知】点呼が完了しました"]
    );
    assert_eq!(
        subjects(&addr_of(FAILURE_GROUP)),
        ["【機器故障】機器故障を記録しました"]
    );

    // webhook は mail が false の控えも送る (メールだけの IT点呼 の着信は送らない)。本文に mail の鍵を残さない
    let http = Arc::new(FakeHttp::default());
    deliver_all(
        app.pg.clone(),
        Sender {
            http: http.clone(),
            sleeper: Arc::new(NoSleep),
        },
        sink(&app.logs),
        events,
    )
    .await;
    let sent: Vec<serde_json::Value> = http
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| serde_json::from_str(b).unwrap())
        .collect();
    let kinds: Vec<&str> = sent.iter().map(|p| p["event"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "tenko_completed",
            "tenko_cancelled",
            "tenko_cancelled",
            "safety_judgment_fail",
            "safety_judgment_fail",
            "equipment_failure",
        ]
    );
    for p in &sent {
        assert!(p.get("mail").is_none(), "{p}");
    }
    assert_eq!(sent[2]["data"]["cancel_reason"], "アルコール検知");
    // 配信の記録にも mail の鍵を残さない
    let recorded: Vec<serde_json::Value> = admin()
        .await
        .query(
            "SELECT payload FROM alc_api.webhook_deliveries WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(recorded.len(), 6);
    assert!(recorded.iter().all(|p| p.get("mail").is_none()));
    assert!(app.logs().is_empty());
}

/// 管理画面からの機器故障の記録は `equipment_failure` を積み、応答の後にグループ「機器故障」へ届く。点呼に結び付く故障は
/// そのセッションの乗務員・点呼の種類・運行管理者を載せ、結び付かなければ null。dev端末の要求では積まない
#[tokio::test]
async fn recorded_failure_queues_equipment_failure() {
    let app = support::app().await;
    let t = tenant().await;
    let emp = employee(t, "故障 七郎").await;
    let s = session(t, emp, "自動点呼", "identity_verified", false, None).await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.tenko_sessions SET responsible_manager_name = '運行 管理者' WHERE id = $1",
            &[&s],
        )
        .await
        .unwrap();
    let uri = "/api/tenko/equipment-failures";
    let linked = call(
        &app,
        "POST",
        uri,
        Some(t),
        Some(json!({
            "failure_type": "measurement_recording_failed", "description": "記録できない",
            "affected_device": "kiosk-1", "detected_at": "2026-12-16T01:00:00Z", "session_id": s
        })),
    )
    .await;
    assert_eq!(linked.status, 201);
    let linked = linked.json();
    let alone = call(
        &app,
        "POST",
        uri,
        Some(t),
        Some(json!({ "failure_type": "manual_report", "description": "手書き" })),
    )
    .await
    .json();
    // 見えないセッション (別のテナントのもの) を指しても記録はし、乗務員は null
    let other = tenant().await;
    let oemp = employee(other, "別 八郎").await;
    let os = session(other, oemp, "自動点呼", "identity_verified", false, None).await;
    let hidden = call(
        &app,
        "POST",
        uri,
        Some(t),
        Some(json!({ "failure_type": "kiosk_offline", "description": "別", "session_id": os })),
    )
    .await;
    // FK の検査は RLS を通らないので記録はできる (乗務員は RLS で引けない)
    assert_eq!(hidden.status, 201);
    let dev = call_with(
        &app,
        "POST",
        uri,
        Some(t),
        &[("X-Device-Dev", "1")],
        Some(json!({ "failure_type": "manual_report", "description": "dev" })),
    )
    .await;
    assert_eq!(dev.status, 201);

    let events = app.outbox.take();
    assert_eq!(events.len(), 3);
    for (tenant_id, e) in &events {
        assert_eq!(*tenant_id, t);
        assert_eq!(e.event_type, "equipment_failure");
        assert_eq!(e.payload["event"], "equipment_failure");
        assert_eq!(e.payload["tenant_id"], json!(t));
        assert!(e.payload.get("mail").is_none());
    }
    let d = &events[0].1.payload["data"];
    assert_eq!(d["failure_id"], linked["id"]);
    assert_eq!(d["failure_type"], "measurement_recording_failed");
    assert_eq!(d["description"], "記録できない");
    assert_eq!(d["device_name"], "kiosk-1");
    assert_eq!(d["detected_at"], linked["detected_at"]);
    assert_eq!(d["session_id"], json!(s));
    assert_eq!(d["employee_id"], json!(emp));
    assert_eq!(d["employee_name"], "故障 七郎");
    assert_eq!(d["tenko_type"], "pre_operation");
    assert_eq!(d["responsible_manager_name"], "運行 管理者");
    assert!(events[0].1.payload["timestamp"]
        .as_str()
        .unwrap()
        .ends_with('Z'));
    let d = &events[1].1.payload["data"];
    assert_eq!(d["failure_id"], alone["id"]);
    for key in [
        "session_id",
        "employee_id",
        "employee_name",
        "tenko_type",
        "responsible_manager_name",
        "device_name",
    ] {
        assert_eq!(d[key], serde_json::Value::Null, "{key}");
    }
    let d = &events[2].1.payload["data"];
    assert_eq!(d["session_id"], json!(os));
    assert_eq!(d["employee_name"], serde_json::Value::Null);

    let g = notify_group(t, FAILURE_GROUP).await;
    let to = addr(t, "kosho");
    notify_member(t, g, Some(&to), true).await;
    let mailer = Arc::new(FakeMailer::default());
    let got = notify_all(&app.pg, Some(&shared(&mailer)), &sink(&app.logs), &events).await;
    assert_eq!(got, (3, 0));
    let mails = mailer.sent_to(&to);
    assert_eq!(mails[0].subject, "【機器故障】機器故障を記録しました");
    assert!(mails[0].body.contains("故障の種類: 測定の記録の失敗\n"));
    assert!(mails[0].body.contains("機器: kiosk-1\n"));
    assert!(mails[0]
        .body
        .contains("検出: 2026-12-16 10:00 (日本時間)\n"));
    assert!(mails[0].body.contains("乗務員: 故障 七郎\n"));
    assert!(!mails[1].body.contains("乗務員"));
    assert!(app.logs().is_empty());
}
