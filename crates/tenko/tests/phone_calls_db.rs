//! 携帯への電話の着信履歴 (`/api/tenko/phone-calls`・`/api/tenko/phone-call-phones`) を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_with, client_as, tenant, App, Got,
    READ_ONLY_ROLE,
};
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
            "caller_name": null, "memo": null, "started_at": at(10), "answered_at": null, "ended_at": null, "dev": false,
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
        ("POST", history, Some(json!({})), "invalid_body"),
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
