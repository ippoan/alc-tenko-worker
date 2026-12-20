//! 携帯への電話の着信履歴 (`/api/tenko/phone-calls`・`/api/tenko/phone-call-phones`) を実 DB で通す。値は架空。

mod support;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, build_with, call_with, client_as,
    employee, rt_client, tenant, App, Got, READ_ONLY_ROLE,
};
use tenko::phone_calls::PhoneOwners;
use uuid::Uuid;

const CALLS: &str = "/api/tenko/phone-calls";
const MAC: &str = "02:00:00:00:00:0a";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];
const DEV_SEAT: &[(&str, &str)] = &[
    ("X-Device-Role", "device-tenko-manager"),
    ("X-Device-Dev", "1"),
];

async fn send(app: &App, t: Uuid, method: &str, uri: &str, body: Option<Value>) -> Got {
    call_with(app, method, uri, Some(t), SEAT, body).await
}

async fn user(app: &App, t: Uuid, role: &str, method: &str, uri: &str, body: Option<Value>) -> Got {
    let id = Uuid::new_v4().to_string();
    let h = [
        ("X-User-ID", id.as_str()),
        ("X-User-Email", "phone-test@example.com"),
        ("X-User-Role", role),
    ];
    call_with(app, method, uri, Some(t), &h, body).await
}

async fn calls(app: &App, t: Uuid, query: &str) -> Vec<Value> {
    let got = send(app, t, "GET", &format!("{CALLS}{query}"), None).await;
    assert_eq!(got.status, 200);
    got.json()["calls"].as_array().unwrap().clone()
}

fn at(min: u32) -> String {
    format!("2026-12-01T01:{min:02}:00Z")
}

#[tokio::test]
async fn auto_calls_are_filled_in_and_never_overwritten() {
    let app = app().await;
    let t = tenant().await;
    let id = Uuid::new_v4();
    let uri = format!("{CALLS}/{id}");
    let put = |body: Value| send(&app, t, "PUT", &uri, Some(body));
    let base = json!({ "phone_mac": MAC, "started_at": at(0) });
    let with = |extra: Value| {
        let mut b = base.clone();
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };

    assert_eq!(put(base.clone()).await.status, 204);
    assert_eq!(
        put(with(json!({ "caller_number": "0300000000" })))
            .await
            .status,
        204
    );
    // 人が名前とメモを書く。自動の行のほかの欄は変わらない
    let edit = json!({ "started_at": at(30), "caller_number": "111", "caller_name": " 架空 商店 ", "memo": "折り返す" });
    assert_eq!(send(&app, t, "PATCH", &uri, Some(edit)).await.status, 204);
    assert_eq!(put(with(json!({ "answered_at": at(1) }))).await.status, 204);
    assert_eq!(put(with(json!({ "ended_at": at(5) }))).await.status, 204);
    // 遅れて届いた古い知らせ・違う値では変わらない
    assert_eq!(
        put(with(
            json!({ "caller_number": "0399999999", "answered_at": at(2), "ended_at": at(9) })
        ))
        .await
        .status,
        204
    );
    assert_eq!(
        calls(&app, t, "").await,
        vec![json!({
            "id": id, "source": "auto", "phone_mac": MAC, "caller_number": "0300000000",
            "caller_name": "架空 商店", "memo": "折り返す",
            "started_at": at(0), "answered_at": at(1), "ended_at": at(5), "dev": false,
            "employee_id": null, "employee_name": null, "employee_code": null,
        })]
    );

    // 終わりが先に届き、後から「出た」が届いても時刻の前後は壊れない
    let late = Uuid::new_v4();
    let late_uri = format!("{CALLS}/{late}");
    for extra in [
        json!({ "ended_at": at(3) }),
        json!({ "answered_at": at(4) }),
    ] {
        let got = send(&app, t, "PUT", &late_uri, Some(with(extra))).await;
        assert_eq!(got.status, 204);
    }
    let all = calls(&app, t, "").await;
    let late = all.iter().find(|c| c["id"] == json!(late)).unwrap();
    assert_eq!(
        (&late["answered_at"], &late["ended_at"]),
        (&Value::Null, &json!(at(3)))
    );

    // 別のテナントの行は、見えず・書き換えられない
    let other = tenant().await;
    assert!(calls(&app, other, "").await.is_empty());
    assert_ne!(
        send(
            &app,
            other,
            "PUT",
            &uri,
            Some(with(json!({ "ended_at": at(8) })))
        )
        .await
        .status,
        204
    );
    assert_logs_clean(
        &app,
        &["0300000000".to_owned(), "架空".to_owned(), MAC.to_owned()],
    );
}

#[tokio::test]
async fn manual_calls_and_phone_names() {
    let app = app().await;
    let t = tenant().await;
    let got = user(
        &app,
        t,
        "admin",
        "POST",
        CALLS,
        Some(json!({ "started_at": at(10), "caller_number": "+81-30-0000", "caller_name": "", "memo": "  " })),
    )
    .await;
    assert_eq!(got.status, 201);
    let id = got.json()["id"].as_str().unwrap().to_owned();
    let uri = format!("{CALLS}/{id}");
    let got = call_with(
        &app,
        "POST",
        CALLS,
        Some(t),
        DEV_SEAT,
        Some(json!({ "started_at": at(20) })),
    )
    .await;
    assert_eq!(got.status, 201);

    let all = calls(&app, t, "").await;
    assert_eq!(all.len(), 2);
    assert_eq!(
        (&all[0]["started_at"], &all[0]["dev"]),
        (&json!(at(20)), &json!(true))
    );
    assert_eq!(
        all[1],
        json!({
            "id": id, "source": "manual", "phone_mac": null, "caller_number": "+81-30-0000",
            "caller_name": null, "memo": null, "started_at": at(10), "answered_at": null, "ended_at": null, "dev": false, "employee_id": null, "employee_name": null, "employee_code": null,
        })
    );
    assert_eq!(calls(&app, t, "?limit=1").await.len(), 1);
    let range = format!("?from={}&to={}", at(10), at(20));
    assert_eq!(calls(&app, t, &range).await.len(), 1);

    // 手入力の行は全部の欄を書き直せる。自動の口では触れない
    let edit = json!({
        "started_at": at(11), "phone_mac": MAC, "caller_number": "0311111111", "caller_name": "架空 太郎",
        "memo": "済", "answered_at": at(12), "ended_at": at(13),
    });
    assert_eq!(
        send(&app, t, "PATCH", &uri, Some(edit.clone()))
            .await
            .status,
        204
    );
    let auto = json!({ "phone_mac": MAC, "started_at": at(0) });
    assert_eq!(send(&app, t, "PUT", &uri, Some(auto)).await.status, 404);
    let row = calls(&app, t, &range).await.remove(0);
    for (k, v) in edit.as_object().unwrap() {
        assert_eq!(&row[k], v, "{k}");
    }

    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 404);
    assert_eq!(send(&app, t, "PATCH", &uri, Some(edit)).await.status, 404);
    assert_eq!(calls(&app, t, "").await.len(), 1);

    // 携帯の名前: 付ける → 変える → 消す (無い名前を消しても成功)
    let phone = format!("/api/tenko/phone-call-phones/{MAC}");
    for (name, want) in [
        (
            "架空 本社",
            json!([{ "phone_mac": MAC, "name": "架空 本社" }]),
        ),
        (
            "架空 営業所",
            json!([{ "phone_mac": MAC, "name": "架空 営業所" }]),
        ),
        (" ", json!([])),
        ("", json!([])),
    ] {
        let got = send(&app, t, "PUT", &phone, Some(json!({ "name": name }))).await;
        assert_eq!(got.status, 204);
        assert_eq!(
            send(&app, t, "GET", CALLS, None).await.json()["phones"],
            want
        );
    }
}

#[tokio::test]
async fn deleted_calls_are_erased_and_do_not_come_back() {
    let app = app().await;
    let t = tenant().await;
    let number = "0344444444";
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let auto = json!({ "phone_mac": MAC, "started_at": at(0), "caller_number": number });
    assert_eq!(
        send(&app, t, "PUT", &uri, Some(auto.clone())).await.status,
        204
    );
    let edit = json!({ "started_at": at(0), "caller_name": "架空 花子", "memo": "用件" });
    assert_eq!(send(&app, t, "PATCH", &uri, Some(edit)).await.status, 204);
    let same = json!({ "started_at": at(10), "caller_number": number });
    assert_eq!(send(&app, t, "POST", CALLS, Some(same)).await.status, 201);

    // 別のテナントからは消せない
    let other = tenant().await;
    assert_eq!(send(&app, other, "DELETE", &uri, None).await.status, 404);
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 404);
    // 消えるのはその 1 件だけ (同じ番号のほかの行は残る)
    let rest = calls(&app, t, "").await;
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0]["caller_number"], number);

    // 鳴っている間の送り直しでも、携帯の履歴の読み直しでも戻らない
    assert_eq!(send(&app, t, "PUT", &uri, Some(auto)).await.status, 404);
    let history = json!({ "phone_mac": MAC, "calls": [
        { "started_at": "2026-12-01T01:00:40Z", "caller_number": number, "answered": false },
    ] });
    let got = send(&app, t, "POST", &format!("{CALLS}/history"), Some(history)).await;
    assert_eq!((got.status, got.json()), (200, json!({ "added": 0 })));
    assert_eq!(calls(&app, t, "").await.len(), 1);

    // 番号・名前・メモは表にも残っていない
    let row = admin()
        .await
        .query_one(
            "SELECT caller_number IS NULL AND caller_name IS NULL AND memo IS NULL, phone_mac \
             FROM alc_api.phone_calls WHERE tenant_id = $1 AND deleted_at IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap();
    assert_eq!((row.get::<_, bool>(0), row.get::<_, &str>(1)), (true, MAC));
    assert_logs_clean(&app, &[number.to_owned(), "架空".to_owned()]);
}

#[tokio::test]
async fn phone_history_fills_only_missing_calls() {
    let app = app().await;
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let live = json!({ "phone_mac": MAC, "started_at": at(5), "caller_number": "0366666666", "ended_at": at(6) });
    assert_eq!(send(&app, t, "PUT", &uri, Some(live)).await.status, 204);

    let history = json!({ "phone_mac": MAC, "calls": [
        // 記録済み (携帯の時計が 20 秒進んでいる)
        { "started_at": "2026-12-01T01:05:20Z", "caller_number": "0366666666", "answered": false },
        { "started_at": at(30), "caller_number": "0377777777", "answered": true },
        { "started_at": at(40), "caller_number": "非通知", "answered": false },
        { "started_at": at(50), "answered": false },
    ] });
    let mut other = history.clone();
    other["phone_mac"] = json!("02:00:00:00:00:0b");
    // 2 回目は何も足さない。別の携帯の同じ時刻の着信は別のもの
    for (body, added) in [(history.clone(), 3), (history, 0), (other, 4)] {
        let uri = format!("{CALLS}/history");
        let got = send(&app, t, "POST", &uri, Some(body)).await;
        assert_eq!((got.status, got.json()), (200, json!({ "added": added })));
    }
    let rows: Vec<Value> = calls(&app, t, "")
        .await
        .into_iter()
        .filter(|c| c["phone_mac"] == MAC && c["started_at"] != json!(at(5)))
        .map(|c| {
            json!([
                c["started_at"],
                c["caller_number"],
                c["answered_at"],
                c["ended_at"]
            ])
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            json!([at(50), null, null, at(50)]),
            json!([at(40), null, null, at(40)]),
            json!([at(30), "0377777777", at(30), null]),
        ]
    );
}

#[tokio::test]
async fn rejects_bad_input_and_other_roles() {
    let app = app().await;
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let history = "/api/tenko/phone-calls/history";
    let phone = format!("/api/tenko/phone-call-phones/{MAC}");
    let ok = json!({ "phone_mac": MAC, "started_at": at(0) });

    for (method, u, body) in [
        ("GET", CALLS, None),
        ("POST", CALLS, Some(ok.clone())),
        ("PUT", uri.as_str(), Some(ok.clone())),
        ("PATCH", uri.as_str(), Some(ok.clone())),
        ("DELETE", uri.as_str(), None),
        ("PUT", phone.as_str(), Some(json!({ "name": "x" }))),
        (
            "POST",
            history,
            Some(json!({ "phone_mac": MAC, "calls": [] })),
        ),
    ] {
        let got = user(&app, t, "viewer", method, u, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {u}");
        let kiosk = [("X-Device-Role", "device-kiosk")];
        let got = call_with(&app, method, u, Some(t), &kiosk, body).await;
        assert_eq!(got.status, 403, "{method} {u}");
    }

    let many: Vec<Value> =
        vec![json!({ "started_at": at(0), "answered": true }); tenko::phone_calls::MAX_HISTORY + 1];
    let long = |n: usize| "あ".repeat(n);
    for (body, word) in [
        (json!({}), "invalid_body"),
        (
            json!({ "started_at": at(0), "phone_mac": "02:00:00:00:00:0A" }),
            "invalid_phone",
        ),
        (
            json!({ "started_at": at(0), "phone_mac": "02-00-00-00-00-0a" }),
            "invalid_phone",
        ),
        (
            json!({ "started_at": at(0), "caller_number": "03 0000" }),
            "invalid_number",
        ),
        (
            json!({ "started_at": at(0), "caller_number": "1".repeat(33) }),
            "invalid_number",
        ),
        (
            json!({ "started_at": at(0), "caller_name": long(101) }),
            "invalid_text",
        ),
        (
            json!({ "started_at": at(0), "memo": long(2001) }),
            "invalid_text",
        ),
        (
            json!({ "started_at": at(0), "memo": "a\u{0}b" }),
            "invalid_text",
        ),
        (
            json!({ "started_at": at(2), "answered_at": at(1) }),
            "invalid_time",
        ),
        (
            json!({ "started_at": at(2), "ended_at": at(1) }),
            "invalid_time",
        ),
        (
            json!({ "started_at": at(0), "answered_at": at(2), "ended_at": at(1) }),
            "invalid_time",
        ),
    ] {
        let got = send(&app, t, "POST", CALLS, Some(body)).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
    for (method, u, body, word) in [
        (
            "PUT",
            uri.as_str(),
            Some(json!({ "started_at": at(0) })),
            "invalid_phone",
        ),
        (
            "GET",
            "/api/tenko/phone-calls?limit=0",
            None,
            "invalid_limit",
        ),
        (
            "GET",
            "/api/tenko/phone-calls?limit=1001",
            None,
            "invalid_limit",
        ),
        (
            "GET",
            "/api/tenko/phone-calls?from=x",
            None,
            "invalid_query",
        ),
        (
            "PUT",
            "/api/tenko/phone-call-phones/x",
            Some(json!({ "name": "x" })),
            "invalid_phone",
        ),
        ("PUT", phone.as_str(), Some(json!({})), "invalid_body"),
        ("POST", history, Some(json!({})), "invalid_phone"),
        (
            "POST",
            history,
            Some(json!({ "phone_mac": "x", "calls": [] })),
            "invalid_phone",
        ),
        (
            "POST",
            history,
            Some(json!({ "phone_mac": MAC, "calls": many })),
            "invalid_limit",
        ),
        (
            "PUT",
            phone.as_str(),
            Some(json!({ "name": long(101) })),
            "invalid_text",
        ),
    ] {
        let got = send(&app, t, method, u, body).await;
        assert_eq!(
            (got.status, got.json()),
            (400, json!({ "error": word })),
            "{u}"
        );
    }
    let got = send(&app, t, "DELETE", "/api/tenko/phone-calls/x", None).await;
    assert_eq!(got.status, 404);
    // ちょうど上限の長さは通る
    let body = json!({ "started_at": at(0), "caller_name": long(100), "memo": long(2000) });
    assert_eq!(send(&app, t, "POST", CALLS, Some(body)).await.status, 201);
}

#[tokio::test]
async fn db_failures_are_500_with_fixed_words() {
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let body = json!({ "phone_mac": MAC, "started_at": at(0), "caller_number": "0322222222" });
    let app = build(client_as(READ_ONLY_ROLE).await);
    for (method, u, b, stage) in [
        ("POST", CALLS, Some(body.clone()), "phone call create"),
        ("PUT", uri.as_str(), Some(body.clone()), "phone call record"),
        ("PATCH", uri.as_str(), Some(body), "phone call edit"),
        ("DELETE", uri.as_str(), None, "phone call delete"),
        (
            "POST",
            "/api/tenko/phone-calls/history",
            Some(json!({ "phone_mac": MAC, "calls": [] })),
            "phone call history",
        ),
        (
            "PUT",
            "/api/tenko/phone-call-phones/02:00:00:00:00:0a",
            Some(json!({ "name": "架空" })),
            "phone name",
        ),
    ] {
        assert_eq!(send(&app, t, method, u, b).await.status, 500, "{stage}");
        let log = app.logs().pop().unwrap();
        assert!(
            log.starts_with(&format!("tenko: {stage} failed: db (")),
            "{log}"
        );
    }
    assert_logs_clean(
        &app,
        &["0322222222".to_owned(), "架空".to_owned(), t.to_string()],
    );
    let app = build(broken_client().await);
    assert_eq!(send(&app, t, "GET", CALLS, None).await.status, 500);
}

type Answer = Result<(u16, Vec<u8>), &'static str>;

/// 偽の LINE WORKS: 聞かれた番号を控え、決めた応答を返す
struct FakeOwners {
    asked: Mutex<Vec<Value>>,
    answer: Mutex<Answer>,
}

impl PhoneOwners for FakeOwners {
    fn post(&self, _tenant: String, body: String) -> BoxFuture<'_, Answer> {
        let mut asked: Value = serde_json::from_str(&body).unwrap();
        let numbers = asked["numbers"].as_array_mut().unwrap();
        numbers.sort_by_key(|n| n.to_string());
        self.asked.lock().unwrap().push(asked["numbers"].take());
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}

fn owners(pairs: &[(&str, &str)]) -> Answer {
    let users: Vec<_> = pairs
        .iter()
        .map(|(n, u)| json!({ "number": n, "user_id": u }))
        .collect();
    Ok((200, json!({ "users": users }).to_string().into_bytes()))
}

async fn app_with_owners(answer: Answer) -> (App, Arc<FakeOwners>) {
    let fake = Arc::new(FakeOwners {
        asked: Mutex::default(),
        answer: Mutex::new(answer),
    });
    let app = build_with(rt_client().await, None, Some(fake.clone()));
    (app, fake)
}

/// 血圧の通知の設定で LINE WORKS に結び付いた社員
async fn linked_employee(t: Uuid, name: &str, user_id: &str) -> Uuid {
    let id = employee(t, name).await;
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.bp_notify_settings (tenant_id, employee_id, lineworks_user_id) VALUES ($1, $2, $3)",
            &[&t, &id, &user_id],
        )
        .await
        .unwrap();
    id
}

/// 結び付きを、変えてから時間がたったことにする
async fn age_settings(t: Uuid) {
    admin()
        .await
        .execute(
            "UPDATE alc_api.bp_notify_settings SET updated_at = now() - interval '1 hour' WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap();
}

const A: &str = "09000000001";
const B: &str = "+819000000002";

#[tokio::test]
async fn numbers_are_linked_to_employees() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a"), (B, "u-b")])).await;
    let t = tenant().await;
    let a = linked_employee(t, "架空 太郎", "u-a").await;
    let gone = linked_employee(t, "架空 次郎", "u-b").await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET deleted_at = now() WHERE id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    let asked = || std::mem::take(&mut *fake.asked.lock().unwrap());
    let of = |rows: &[Value], at: String| {
        let c = rows.iter().find(|c| c["started_at"] == json!(at)).unwrap();
        (c["employee_id"].clone(), c["employee_name"].clone())
    };
    let linked = (json!(a), json!("架空 太郎"));
    let none = (Value::Null, Value::Null);

    // 自動の行: 番号が初めて入ったときだけ聞く (鳴り始め・出た・終わったでは聞かない)
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    for extra in [
        json!({}),
        json!({ "caller_number": A }),
        json!({ "caller_number": A, "answered_at": at(1) }),
    ] {
        let mut body = json!({ "phone_mac": MAC, "started_at": at(0) });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(send(&app, t, "PUT", &uri, Some(body)).await.status, 204);
    }
    assert_eq!(asked(), [json!([A])]);
    assert_eq!(of(&calls(&app, t, "").await, at(0)), linked);

    age_settings(t).await;
    // 携帯の履歴から足した着信。削除済みの社員には結び付けない。何も足さなければ聞かない
    let history = json!({ "phone_mac": MAC, "calls": [
        { "started_at": at(10), "caller_number": A, "answered": true },
        { "started_at": at(20), "caller_number": B, "answered": false },
    ] });
    for _ in 0..2 {
        let uri = format!("{CALLS}/history");
        let got = send(&app, t, "POST", &uri, Some(history.clone())).await;
        assert_eq!(got.status, 200);
    }
    assert_eq!(asked(), [json!([B, A])]);
    let rows = calls(&app, t, "").await;
    assert_eq!(of(&rows, at(10)), linked);
    assert_eq!(of(&rows, at(20)), none);

    // 手入力: 番号が無ければ聞かない。名前だけの書き直しでは社員を変えず、番号を変えたら外して引き直す
    let manual = |number: Option<&str>| json!({ "started_at": at(30), "caller_number": number });
    let got = send(&app, t, "POST", CALLS, Some(manual(None))).await;
    let uri = format!("{CALLS}/{}", got.json()["id"].as_str().unwrap());
    assert!(asked().is_empty());
    let patch = |body: Value| send(&app, t, "PATCH", &uri, Some(body));
    assert_eq!(patch(manual(Some(A))).await.status, 204);
    assert_eq!(asked().len(), 1);
    assert_eq!(of(&calls(&app, t, "").await, at(30)), linked);
    let mut named = manual(Some(A));
    named["memo"] = json!("用件");
    assert_eq!(patch(named).await.status, 204);
    assert!(asked().is_empty());
    assert_eq!(of(&calls(&app, t, "").await, at(30)), linked);
    assert_eq!(patch(manual(Some("0300000000"))).await.status, 204);
    assert_eq!(of(&calls(&app, t, "").await, at(30)), none);
    let got = send(&app, t, "POST", CALLS, Some(manual(Some(A)))).await;
    assert_eq!(got.status, 201);

    // 紐づけ済みの着信も消せて、社員は残らない
    let uri = format!("{CALLS}/{}", got.json()["id"].as_str().unwrap());
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.phone_calls WHERE tenant_id = $1 AND deleted_at IS NOT NULL AND employee_id IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn linking_an_employee_later_fills_past_calls() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a")])).await;
    let t = tenant().await;
    let history = json!({ "phone_mac": MAC, "calls": [{ "started_at": at(0), "caller_number": A, "answered": true }] });
    let uri = format!("{CALLS}/history");
    let read = || send(&app, t, "POST", &uri, Some(history.clone()));
    assert_eq!(read().await.json(), json!({ "added": 1 }));
    assert_eq!(calls(&app, t, "").await[0]["employee_id"], Value::Null);
    // 何も増えず、結び付きも変わっていなければ聞かない
    read().await;
    assert_eq!(fake.asked.lock().unwrap().len(), 1);
    // 管理画面で結び付けた後は、着信が増えなくても付く
    let a = linked_employee(t, "架空 太郎", "u-a").await;
    assert_eq!(read().await.json(), json!({ "added": 0 }));
    assert_eq!(calls(&app, t, "").await[0]["employee_id"], json!(a));
    // 付き終われば聞かない
    read().await;
    assert_eq!(fake.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn relink_on_demand_fills_and_corrects() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a")])).await;
    let t = tenant().await;
    let uri = format!("{CALLS}/history");
    let relink = || send(&app, t, "POST", &uri, Some(json!({ "relink": true })));
    let got = relink().await;
    assert_eq!(
        (got.status, got.json()),
        (200, json!({ "added": 0, "linked": 0 }))
    );
    let wrong = linked_employee(t, "架空 太郎", "u-a").await;
    let recent = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    let old = (chrono::Utc::now() - chrono::Duration::days(60)).to_rfc3339();
    for at in [&recent, &old] {
        let body = json!({ "started_at": at, "caller_number": A });
        assert_eq!(send(&app, t, "POST", CALLS, Some(body)).await.status, 201);
    }
    let employees = || async {
        calls(&app, t, "")
            .await
            .iter()
            .map(|c| c["employee_id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(employees().await, [json!(wrong), json!(wrong)]);
    // 結び付けの間違いを直した: 30 日以内の着信だけを付け替える
    admin()
        .await
        .execute(
            "DELETE FROM alc_api.bp_notify_settings WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap();
    let right = linked_employee(t, "架空 次郎", "u-a").await;
    assert_eq!(relink().await.json(), json!({ "added": 0, "linked": 1 }));
    assert_eq!(employees().await, [json!(right), json!(wrong)]);
    *fake.answer.lock().unwrap() = Err("fetch");
    let got = relink().await;
    assert_eq!(
        (got.status, got.json()),
        (502, json!({ "error": "lineworks_unavailable" }))
    );
}

#[tokio::test]
async fn link_failures_keep_the_call_and_are_retried() {
    let t = tenant().await;
    let a = linked_employee(t, "架空 太郎", "u-a").await;
    let post = |at: String| json!({ "started_at": at, "caller_number": A });
    let (app, fake) = app_with_owners(Err("fetch")).await;
    for (i, (answer, word)) in [
        (Err("fetch"), "fetch"),
        (Ok((502, Vec::new())), "status"),
        (Ok((200, b"{}".to_vec())), "body"),
    ]
    .into_iter()
    .enumerate()
    {
        *fake.answer.lock().unwrap() = answer;
        let got = send(&app, t, "POST", CALLS, Some(post(at(i as u32)))).await;
        assert_eq!(got.status, 201);
        assert_eq!(
            app.logs().pop().unwrap(),
            format!("tenko: phone call link failed: lineworks ({word})")
        );
    }
    // DB の失敗 (text に入らない文字)
    *fake.answer.lock().unwrap() = owners(&[(A, "\0")]);
    let got = send(&app, t, "POST", CALLS, Some(post(at(4)))).await;
    assert_eq!(got.status, 201);
    let log = app.logs().pop().unwrap();
    assert!(
        log.starts_with("tenko: phone call link failed: db ("),
        "{log}"
    );
    // 持ち主が居なければそのまま。次の着信で、前の分もまとめて付く
    *fake.answer.lock().unwrap() = owners(&[]);
    assert_eq!(
        send(&app, t, "POST", CALLS, Some(post(at(5)))).await.status,
        201
    );
    *fake.answer.lock().unwrap() = owners(&[(A, "u-a")]);
    assert_eq!(
        send(&app, t, "POST", CALLS, Some(post(at(6)))).await.status,
        201
    );
    let rows = calls(&app, t, "").await;
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|c| c["employee_id"] == json!(a)));
    assert_logs_clean(&app, &[A.to_owned(), "架空".to_owned(), t.to_string()]);

    // 番号の無い着信だけが増えたときは聞かない
    let other = tenant().await;
    fake.asked.lock().unwrap().clear();
    let hidden = json!({ "phone_mac": MAC, "calls": [{ "started_at": at(0), "answered": false }] });
    let uri = format!("{CALLS}/history");
    let got = send(&app, other, "POST", &uri, Some(hidden)).await;
    assert_eq!(got.json(), json!({ "added": 1 }));
    assert!(fake.asked.lock().unwrap().is_empty());

    // binding が無い (ローカルなど)
    let app = support::app().await;
    let got = send(&app, other, "POST", CALLS, Some(post(at(0)))).await;
    assert_eq!(got.status, 201);
    assert_eq!(
        app.logs(),
        ["tenko: phone call link failed: lineworks (no binding)"]
    );
}
