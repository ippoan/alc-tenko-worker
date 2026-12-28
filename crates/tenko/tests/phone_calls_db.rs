//! 携帯への電話の着信履歴 (`/api/tenko/phone-calls`・`/api/tenko/phone-call-phones`) を実 DB で通す。値は架空。

mod support;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, build_with, call_with, client_as,
    employee, function_only_client, notify_group, office, rt_client, tenant, App, Got,
    READ_ONLY_ROLE,
};
use tenko::phone_calls::{
    notice_text, PhoneOwners, Unnamed, BY_PHONE_PATH, MESSAGES_PATH, NOTICE_GROUP,
};
use uuid::Uuid;

const CALLS: &str = "/api/tenko/phone-calls";
const MAC: &str = "02:00:00:00:00:0a";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];
const DEV_SEAT: &[(&str, &str)] = &[
    ("X-Device-Role", "device-tenko-manager"),
    ("X-Device-Dev", "1"),
];

const KIOSK: &[(&str, &str)] = &[("X-Device-Role", "device-kiosk")];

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
            "employee_id": null, "employee_name": null, "employee_code": null, "employee_department": null, "employee_office": null, "book_name": null, "tenko_kinds": [], "tenko_auto": false, "lineworks_match": null, "phone_contact_name": null, "sheet_date": null, "sheet_vehicle": null, "position": null,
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
            "caller_name": null, "memo": null, "started_at": at(10), "answered_at": null, "ended_at": null, "dev": false, "employee_id": null, "employee_name": null, "employee_code": null, "employee_department": null, "employee_office": null, "book_name": null, "tenko_kinds": [], "tenko_auto": false, "lineworks_match": null, "phone_contact_name": null, "sheet_date": null, "sheet_vehicle": null, "position": null,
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

/// 一覧の、鳴り始めと携帯の連絡先の名前の組 (新しい順)
async fn contact_names(app: &App, t: Uuid) -> Vec<Value> {
    calls(app, t, "")
        .await
        .into_iter()
        .map(|c| json!([c["started_at"], c["phone_contact_name"]]))
        .collect()
}

#[tokio::test]
async fn phone_history_keeps_the_contact_name() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let live = |min: u32, number: &str| json!({ "phone_mac": MAC, "started_at": at(min), "caller_number": number });
    let put = |t: Uuid, body: Value| {
        let uri = format!("{CALLS}/{}", Uuid::new_v4());
        let app = &app;
        async move {
            assert_eq!(send(app, t, "PUT", &uri, Some(body)).await.status, 204);
            uri
        }
    };
    // ライブで記録済みの行・消した行・番号の違う行。別のテナントにも同じ携帯・同じ時刻の行
    put(t, live(5, "0311110001")).await;
    let deleted = put(t, live(10, "0311110002")).await;
    assert_eq!(send(&app, t, "DELETE", &deleted, None).await.status, 204);
    put(t, live(15, "0311110003")).await;
    put(other, live(5, "0311110001")).await;

    let long = "名".repeat(101);
    let history = |first: &str| {
        json!({ "phone_mac": MAC, "calls": [
            // 記録済み (携帯の時計が 20 秒進んでいる)
            { "started_at": "2026-12-01T01:05:20Z", "caller_number": "0311110001", "answered": true, "contact_name": first },
            { "started_at": "2026-12-01T01:10:10Z", "caller_number": "0311110002", "answered": false, "contact_name": "架空 消子" },
            { "started_at": at(15), "caller_number": "0311110009", "answered": false, "contact_name": "架空 違子" },
            // 記録の無い着信
            { "started_at": at(30), "caller_number": "0311110004", "answered": true, "contact_name": "  架空 次郎  " },
            { "started_at": at(40), "caller_number": "0311110005", "answered": false, "contact_name": long },
            { "started_at": at(50), "caller_number": "0311110006", "answered": false, "contact_name": " " },
        ] })
    };
    let uri = format!("{CALLS}/history");
    let got = send(&app, t, "POST", &uri, Some(history("架空 太郎"))).await;
    assert_eq!((got.status, got.json()), (200, json!({ "added": 3 })));
    assert_eq!(
        contact_names(&app, t).await,
        vec![
            json!([at(50), null]),
            json!([at(40), "名".repeat(100)]),
            json!([at(30), "架空 次郎"]),
            json!([at(15), null]),
            json!([at(5), "架空 太郎"]),
        ]
    );
    // 手入力の名前とは別の欄
    assert_eq!(calls(&app, t, "").await[4]["caller_name"], Value::Null);
    assert_eq!(contact_names(&app, other).await, vec![json!([at(5), null])]);

    // 連絡先の名前が変わっていれば書き換える (足す行は無い)
    let got = send(&app, t, "POST", &uri, Some(history("架空 太郎 (新)"))).await;
    assert_eq!((got.status, got.json()), (200, json!({ "added": 0 })));
    assert_eq!(
        calls(&app, t, "").await[4]["phone_contact_name"],
        "架空 太郎 (新)"
    );

    // 消した行は表にも残らない
    let row = admin()
        .await
        .query_one(
            "SELECT phone_contact_name FROM alc_api.phone_calls WHERE tenant_id = $1 AND deleted_at IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Option<String>>(0), None);
    assert_logs_clean(&app, &["0311110001".to_owned(), "架空".to_owned()]);
}

#[tokio::test]
async fn deleting_or_renumbering_drops_the_contact_name() {
    let app = app().await;
    let t = tenant().await;
    let live = format!("{CALLS}/{}", Uuid::new_v4());
    let body = json!({ "phone_mac": MAC, "started_at": at(0), "caller_number": "0322220001" });
    assert_eq!(send(&app, t, "PUT", &live, Some(body)).await.status, 204);
    let manual = json!({ "phone_mac": MAC, "started_at": at(20), "caller_number": "0322220002" });
    let got = send(&app, t, "POST", CALLS, Some(manual)).await;
    assert_eq!(got.status, 201);
    let manual = format!("{CALLS}/{}", got.json()["id"].as_str().unwrap());
    let history = json!({ "phone_mac": MAC, "calls": [
        { "started_at": at(0), "caller_number": "0322220001", "answered": true, "contact_name": "架空 一郎" },
        { "started_at": at(20), "caller_number": "0322220002", "answered": true, "contact_name": "架空 二郎" },
    ] });
    let got = send(&app, t, "POST", &format!("{CALLS}/history"), Some(history)).await;
    assert_eq!((got.status, got.json()), (200, json!({ "added": 0 })));
    assert_eq!(
        contact_names(&app, t).await,
        vec![json!([at(20), "架空 二郎"]), json!([at(0), "架空 一郎"])]
    );

    // 名前・メモだけの書き直しでは残り、番号を書き直すと外れる
    let same = json!({ "phone_mac": MAC, "started_at": at(20), "caller_number": "0322220002", "memo": "用件" });
    assert_eq!(
        send(&app, t, "PATCH", &manual, Some(same)).await.status,
        204
    );
    assert_eq!(
        calls(&app, t, "").await[0]["phone_contact_name"],
        "架空 二郎"
    );
    let renumber = json!({ "phone_mac": MAC, "started_at": at(20), "caller_number": "0322220003" });
    assert_eq!(
        send(&app, t, "PATCH", &manual, Some(renumber)).await.status,
        204
    );
    // 自動の行は名前とメモの書き直しでは変わらない
    let named = json!({ "started_at": at(0), "caller_name": "架空 手入力" });
    assert_eq!(send(&app, t, "PATCH", &live, Some(named)).await.status, 204);
    assert_eq!(
        contact_names(&app, t).await,
        vec![json!([at(20), null]), json!([at(0), "架空 一郎"])]
    );

    assert_eq!(send(&app, t, "DELETE", &live, None).await.status, 204);
    let row = admin()
        .await
        .query_one(
            "SELECT phone_contact_name FROM alc_api.phone_calls WHERE tenant_id = $1 AND deleted_at IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Option<String>>(0), None);
}

#[tokio::test]
async fn sheet_dates_are_set_kept_and_cleared() {
    let app = app().await;
    let t = tenant().await;
    let got = send(
        &app,
        t,
        "POST",
        CALLS,
        Some(json!({ "started_at": at(10) })),
    )
    .await;
    assert_eq!(got.status, 201);
    let uri = format!("{CALLS}/{}", got.json()["id"].as_str().unwrap());
    // 載せる日付を付ける → 送らなければ今のまま → "" で外す (着信の日に戻す)
    for (body, want) in [
        (
            json!({ "started_at": at(10), "tenko_kinds": ["post"], "sheet_date": "2026-11-30" }),
            json!("2026-11-30"),
        ),
        (json!({ "started_at": at(10) }), json!("2026-11-30")),
        (
            json!({ "started_at": at(10), "sheet_date": "" }),
            json!(null),
        ),
    ] {
        assert_eq!(send(&app, t, "PATCH", &uri, Some(body)).await.status, 204);
        let row = calls(&app, t, "").await.remove(0);
        assert_eq!(
            (&row["sheet_date"], &row["tenko_kinds"]),
            (&want, &json!(["post"]))
        );
    }
    // 手で選んだ車番も同じ形
    for (body, want) in [
        (json!({ "sheet_vehicle": "3882" }), json!("3882")),
        (json!({}), json!("3882")),
        (json!({ "sheet_vehicle": "" }), json!(null)),
    ] {
        let mut body = body;
        body["started_at"] = json!(at(10));
        assert_eq!(send(&app, t, "PATCH", &uri, Some(body)).await.status, 204);
        assert_eq!(calls(&app, t, "").await[0]["sheet_vehicle"], want);
    }
    assert!(app.logs().is_empty());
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
        ("PATCH", uri.as_str(), Some(ok.clone())),
        ("DELETE", uri.as_str(), None),
        ("PUT", phone.as_str(), Some(json!({ "name": "x" }))),
        ("POST", history, Some(json!({ "relink": true }))),
    ] {
        let got = user(&app, t, "viewer", method, u, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {u}");
        let got = call_with(&app, method, u, Some(t), KIOSK, body).await;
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
            json!({ "started_at": at(0), "tenko_kinds": ["pre", "x"] }),
            "invalid_tenko_kinds",
        ),
        (
            json!({ "started_at": at(0), "sheet_date": "2026-02-30" }),
            "invalid_sheet_date",
        ),
        (
            json!({ "started_at": at(0), "sheet_vehicle": "12345678901" }),
            "invalid_sheet_vehicle",
        ),
        (
            json!({ "started_at": at(0), "sheet_date": "2026-2-3" }),
            "invalid_sheet_date",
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

/// ログインした人 (users の行。LINE WORKS の userId `lineworks_id`) で着信の一覧を引く
/// ESP32 をつないだキオスク: 自動の 1 件と携帯の履歴を足すだけ。応答に番号・名前は無く、ほかの鍵は通らない
#[tokio::test]
async fn a_kiosk_only_records_calls() {
    let app = app().await;
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let history = "/api/tenko/phone-calls/history";
    let one = json!({ "phone_mac": MAC, "started_at": at(0), "caller_number": "0300000000" });
    let past = json!({ "phone_mac": MAC, "calls": [{ "started_at": at(30), "caller_number": "0300000001", "answered": false }] });

    for (method, u, body) in [("PUT", uri.as_str(), &one), ("POST", history, &past)] {
        let twice = [KIOSK, SEAT].concat();
        for headers in [&[][..], &[("X-Device-Role", "device-bp-station")], &twice] {
            let got = call_with(&app, method, u, Some(t), headers, Some(body.clone())).await;
            assert_eq!(got.status, 403, "{method} {headers:?}");
        }
        let got = user(&app, t, "viewer", method, u, Some(body.clone())).await;
        assert_eq!(got.status, 403, "{method} viewer");
    }
    assert!(calls(&app, t, "").await.is_empty());

    let got = call_with(&app, "PUT", &uri, Some(t), KIOSK, Some(one)).await;
    assert_eq!(got.status, 204);
    let got = call_with(&app, "POST", history, Some(t), KIOSK, Some(past)).await;
    assert_eq!((got.status, got.json()), (200, json!({ "added": 1 })));
    assert_eq!(calls(&app, t, "").await.len(), 2);
}

async fn list_as(app: &App, t: Uuid, id: Uuid, role: &str) -> Got {
    let id = id.to_string();
    let h = [
        ("X-User-ID", id.as_str()),
        ("X-User-Email", "login-test@example.com"),
        ("X-User-Role", role),
    ];
    call_with(app, "GET", CALLS, Some(t), &h, None).await
}

async fn login_user(t: Uuid, lineworks_id: &str) -> Uuid {
    let id = Uuid::new_v4();
    exec(
        "INSERT INTO alc_api.users (id, tenant_id, email, name, role, lineworks_id) VALUES ($1, $2, 'login-test@example.com', '架空 運行', 'viewer', $3)",
        &[&id, &t, &lineworks_id],
    )
    .await;
    id
}

/// LINE WORKS で結び付いた社員 (役割 `roles`) を持つ、ログインした人
async fn linked_login(t: Uuid, roles: &[&str]) -> (Uuid, Uuid) {
    let lineworks_id = format!("lw-{}", Uuid::new_v4());
    let user = login_user(t, &lineworks_id).await;
    let employee = linked_employee(t, "架空 運行", &lineworks_id).await;
    exec(
        "UPDATE alc_api.employees SET role = $2 WHERE id = $1",
        &[&employee, &roles],
    )
    .await;
    (user, employee)
}

#[tokio::test]
async fn logged_in_managers_can_use_the_calls_without_a_seat() {
    let app = app().await;
    let t = tenant().await;
    // ログインの役割が manager なら、結び付きを見ずに通す
    assert_eq!(
        list_as(&app, t, Uuid::new_v4(), "manager").await.status,
        200
    );
    // viewer でも、LINE WORKS で結び付いた社員の役割に manager / admin が在れば通す
    let (manager, _) = linked_login(t, &["driver", "manager"]).await;
    let (admin_employee, _) = linked_login(t, &["admin"]).await;
    let (driver, _) = linked_login(t, &["driver"]).await;
    let (left, left_employee) = linked_login(t, &["manager"]).await;
    leave(left_employee).await;
    let other = tenant().await;
    for (id, tenant, want) in [
        (manager, t, 200),
        (admin_employee, t, 200),
        (driver, t, 403),
        // 削除した社員・別のテナント・users に行の無い人は通さない
        (left, t, 403),
        (manager, other, 403),
        (Uuid::new_v4(), t, 403),
    ] {
        let got = list_as(&app, tenant, id, "viewer").await;
        assert_eq!(got.status, want, "{id}");
        if want == 403 {
            assert_eq!(got.json(), json!({ "error": "forbidden" }));
        }
    }
    assert!(app.logs().is_empty());

    // 結び付きを引けなければ 500 (固定の語)
    let broken = build(broken_client().await);
    let got = list_as(&broken, t, driver, "viewer").await;
    assert_eq!(
        (got.status, got.json()),
        (500, json!({ "error": "internal_error" }))
    );
    let log = broken.logs().pop().unwrap();
    assert!(
        log.starts_with("tenko: manager check failed: db ("),
        "{log}"
    );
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

/// 偽の LINE WORKS: 聞かれた番号・送られた知らせを控え、決めた応答を返す
struct FakeOwners {
    asked: Mutex<Vec<Value>>,
    answer: Mutex<Answer>,
    /// 届いた知らせ (宛先, 本文)
    sent: Mutex<Vec<(String, String)>>,
    /// 知らせが届かない宛先と、その応答
    refuse: Mutex<Vec<(&'static str, Answer)>>,
}

impl FakeOwners {
    fn take_sent(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn message(&self, body: &Value) -> Answer {
        let to = body["to"]["user_id"].as_str().unwrap();
        let text = body["content"]["text"].as_str().unwrap();
        assert_eq!(
            *body,
            json!({ "to": { "user_id": to }, "content": { "type": "text", "text": text } })
        );
        let refuse = self.refuse.lock().unwrap();
        if let Some((_, answer)) = refuse.iter().find(|(id, _)| *id == to) {
            return answer.clone();
        }
        self.sent
            .lock()
            .unwrap()
            .push((to.to_owned(), text.to_owned()));
        Ok((204, Vec::new()))
    }
}

impl PhoneOwners for FakeOwners {
    fn post(&self, _tenant: String, path: &'static str, body: String) -> BoxFuture<'_, Answer> {
        let mut asked: Value = serde_json::from_str(&body).unwrap();
        if path == MESSAGES_PATH {
            let answer = self.message(&asked);
            return Box::pin(async move { answer });
        }
        assert_eq!(path, BY_PHONE_PATH);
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

/// 2 人以上が同じ番号 (`shared`) も返す、今の応答
fn owners_and_shared(pairs: &[(&str, &str)], shared: &[&str]) -> Answer {
    let (status, body) = owners(pairs)?;
    let mut body: Value = serde_json::from_slice(&body).unwrap();
    body["shared"] = json!(shared);
    Ok((status, body.to_string().into_bytes()))
}

async fn app_with_owners(answer: Answer) -> (App, Arc<FakeOwners>) {
    let fake = Arc::new(FakeOwners {
        asked: Mutex::default(),
        answer: Mutex::new(answer),
        sent: Mutex::default(),
        refuse: Mutex::default(),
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

/// 「着信の名前なし」のグループに、LINE WORKS の宛先を入れる
async fn notice_member(t: Uuid, group: Uuid, user_id: &str, enabled: bool) {
    admin()
        .await
        .execute(
            "WITH r AS (INSERT INTO alc_api.notify_recipients (tenant_id, name, provider, lineworks_user_id, enabled) \
               VALUES ($1, '受信者', 'lineworks', $2, $3) RETURNING id) \
             INSERT INTO alc_api.notify_recipient_groups (group_id, recipient_id) SELECT $4, id FROM r",
            &[&t, &user_id, &enabled, &group],
        )
        .await
        .unwrap();
}

/// 知らせた印の付いた行の数
async fn marked(t: Uuid) -> i64 {
    admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.phone_calls WHERE tenant_id = $1 AND name_notified_at IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap()
        .get(0)
}

/// 手入力の着信 (id)
async fn post_call(app: &App, t: Uuid, body: Value) -> String {
    let got = send(app, t, "POST", CALLS, Some(body)).await;
    assert_eq!(got.status, 201);
    got.json()["id"].as_str().unwrap().to_owned()
}

const IN: &str = "(LINE WORKS にあり・社員と未結び付け)";
const OUT: &str = "(LINE WORKS に無い番号)";
const TO_LINK: &str = "\n着信履歴の「社員と結び付ける」で社員を選ぶと、名前が付きます";
const TO_BOOK: &str = "\n着信履歴の「電話帳に登録」で名前を付けると、次から知らせません";

fn notice(lines: &str, guide: &str) -> String {
    format!("【名前の付かない着信】\n{lines}{guide}")
}

#[test]
fn notice_lists_up_to_20_calls() {
    // i 分の着信。番号は 2 つだけで、同じ番号でも着信ごとに 1 行
    let text = |n: u32| {
        let call = |i: u32| Unnamed {
            id: Uuid::new_v4(),
            number: format!("0900000000{}", i % 2),
            started_at: at(i).parse().unwrap(),
            phone: None,
            lineworks_match: None,
            count: 1,
        };
        notice_text((1..=n).map(call).collect())
    };
    let lines = |from: u32, to: u32| {
        (from..=to)
            .rev()
            .map(|i| format!("12/01 10:{i:02} 0900000000{} {OUT}\n", i % 2))
            .collect::<String>()
    };
    assert_eq!(text(20), notice(&lines(1, 20), TO_BOOK));
    let more = format!("{}ほか 1 件\n", lines(2, 21));
    assert_eq!(text(21), notice(&more, TO_BOOK));
}

#[tokio::test]
async fn every_unnamed_call_is_noticed_once() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a"), (B, "u-b")])).await;
    let t = tenant().await;
    let phone = format!("/api/tenko/phone-call-phones/{MAC}");
    let name = json!({ "name": "架空 本社" });
    assert_eq!(send(&app, t, "PUT", &phone, Some(name)).await.status, 204);
    let history = |calls: Value| {
        let body = json!({ "phone_mac": MAC, "calls": calls });
        send(
            &app,
            t,
            "POST",
            "/api/tenko/phone-calls/history",
            Some(body),
        )
    };

    const OUTSIDE: &str = "0300000000";
    // グループが無い・使える宛先が居ない間は、送らず印も付けない
    let first = json!([{ "started_at": at(0), "caller_number": A, "answered": true }]);
    assert_eq!(history(first).await.status, 200);
    let group = notify_group(t, NOTICE_GROUP).await;
    notice_member(t, group, "u-off", false).await;
    // 別のテナントの同じ名前のグループの人には送らない
    let other = tenant().await;
    notice_member(other, notify_group(other, NOTICE_GROUP).await, "u-x", true).await;
    let second = json!([{ "started_at": at(10), "caller_number": A, "answered": true }]);
    assert_eq!(history(second).await.status, 200);
    assert!(fake.take_sent().is_empty());
    assert_eq!(marked(t).await, 0);

    // 宛先が入った: 前の着信も合わせて、着信ごとに 1 行の 1 通を、1 人ずつに。LINE WORKS に無い番号も、番号の無い着信は除く
    notice_member(t, group, "u-boss", true).await;
    notice_member(t, group, "u-sub", true).await;
    let third = json!([
        { "started_at": at(20), "caller_number": A, "answered": false },
        { "started_at": at(30), "caller_number": B, "answered": false },
        { "started_at": at(40), "caller_number": OUTSIDE, "answered": false },
        { "started_at": at(45), "caller_number": null, "answered": false },
    ]);
    assert_eq!(history(third.clone()).await.status, 200);
    let line = |min: u32, number: &str, label: &str| {
        format!("12/01 10:{min:02} 架空 本社 {number} {label}\n")
    };
    let text = notice(
        &[
            line(40, OUTSIDE, OUT),
            line(30, B, IN),
            line(20, A, IN),
            line(10, A, IN),
            line(0, A, IN),
        ]
        .concat(),
        &format!("{TO_LINK}{TO_BOOK}"),
    );
    assert_eq!(
        fake.take_sent(),
        [
            ("u-boss".to_owned(), text.clone()),
            ("u-sub".to_owned(), text)
        ]
    );
    assert_eq!(marked(t).await, 5);

    // 同じ着信を読み直しても (結び付きを変えた直後の引き直しも)、名前を取り直しても、もう知らせない
    linked_employee(t, "架空 次郎", "u-z").await;
    let asked = fake.asked.lock().unwrap().len();
    assert_eq!(history(third).await.json()["added"], 0);
    let relink = json!({ "relink": true });
    let uri = format!("{CALLS}/history");
    assert_eq!(send(&app, t, "POST", &uri, Some(relink)).await.status, 200);
    assert_eq!(fake.asked.lock().unwrap().len(), asked + 2);
    assert!(fake.take_sent().is_empty());

    // 同じ番号でも、次の着信はまた知らせる (前の着信は載せない。携帯の名前が無ければ時刻と番号だけ)
    for (min, number, label, guide) in [(50, A, IN, TO_LINK), (51, OUTSIDE, OUT, TO_BOOK)] {
        post_call(
            &app,
            t,
            json!({ "started_at": at(min), "caller_number": number }),
        )
        .await;
        let sent = fake.take_sent();
        assert_eq!(sent.len(), 2);
        let line = format!("12/01 10:{min} {number} {label}\n");
        assert_eq!(sent[0].1, notice(&line, guide));
    }
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn one_call_is_one_notice_through_all_its_writes() {
    let (app, fake) = app_with_owners(owners(&[])).await;
    let t = tenant().await;
    notice_member(t, notify_group(t, NOTICE_GROUP).await, "u-boss", true).await;
    const NUMBER: &str = "0300000000";
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let write = |extra: Value| {
        let mut body = json!({ "phone_mac": MAC, "started_at": at(0) });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        send(&app, t, "PUT", &uri, Some(body))
    };
    let answered = json!({ "caller_number": NUMBER, "answered_at": at(1) });
    let ended = json!({ "caller_number": NUMBER, "answered_at": at(1), "ended_at": at(2) });

    // 鳴り始め (番号はまだ無い) では送らない
    assert_eq!(write(json!({})).await.status, 204);
    assert!(fake.take_sent().is_empty());
    // 番号が分かったとき、持ち主を引けなければ送らず、印も付けない
    *fake.answer.lock().unwrap() = Err("fetch");
    assert_eq!(write(json!({ "caller_number": NUMBER })).await.status, 204);
    assert!(fake.take_sent().is_empty());
    assert_eq!(marked(t).await, 0);
    // 次の着信の書き込みが続いても、送るのは 1 通だけ。送れなかった前の着信も載る
    *fake.answer.lock().unwrap() = owners(&[]);
    let next = format!("{CALLS}/{}", Uuid::new_v4());
    for extra in [
        json!({}),
        json!({ "caller_number": NUMBER }),
        json!({ "caller_number": NUMBER }),
        json!({ "caller_number": NUMBER, "answered_at": at(31) }),
        json!({ "caller_number": NUMBER, "answered_at": at(31), "ended_at": at(32) }),
    ] {
        let mut body = json!({ "phone_mac": MAC, "started_at": at(30) });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(send(&app, t, "PUT", &next, Some(body)).await.status, 204);
    }
    assert_eq!(write(answered).await.status, 204);
    assert_eq!(write(ended).await.status, 204);
    let lines = format!("12/01 10:30 {NUMBER} {OUT}\n12/01 10:00 {NUMBER} {OUT}\n");
    assert_eq!(
        fake.take_sent(),
        [("u-boss".to_owned(), notice(&lines, TO_BOOK))]
    );

    // 携帯の履歴で同じ着信を読み直しても増えない
    let body = json!({ "phone_mac": MAC, "calls": [
        { "started_at": at(0), "caller_number": NUMBER, "answered": true },
        { "started_at": at(30), "caller_number": NUMBER, "answered": true },
    ] });
    let uri = format!("{CALLS}/history");
    let got = send(&app, t, "POST", &uri, Some(body)).await;
    assert_eq!(got.json()["added"], 0);
    assert!(fake.take_sent().is_empty());
    assert_eq!(marked(t).await, 2);
    assert_eq!(
        app.logs(),
        ["tenko: phone call link failed: lineworks (fetch)"]
    );
}

#[tokio::test]
async fn linked_named_and_dev_calls_are_not_noticed() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a"), (B, "u-b")])).await;
    let t = tenant().await;
    notice_member(t, notify_group(t, NOTICE_GROUP).await, "u-boss", true).await;

    // 社員と結び付いた人。7 日より前に足した、社員の付いていない行が残っていても知らせない
    // (着信の時刻は固定する。今から数えると、着信のまとめのテストの期間 12/18〜12/20 に入る日がある)
    linked_employee(t, "架空 太郎", "u-a").await;
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.phone_calls (tenant_id, source, caller_number, started_at, created_at) \
             VALUES ($1, 'manual', $2, '2026-12-01T00:00:00Z', now() - interval '8 days')",
            &[&t, &A],
        )
        .await
        .unwrap();
    post_call(&app, t, json!({ "started_at": at(0), "caller_number": A })).await;

    // 人が名前を書いた番号は、次の着信でも知らせない
    let named = json!({ "started_at": at(1), "caller_number": B, "caller_name": "架空 商店" });
    let id = post_call(&app, t, named).await;
    post_call(&app, t, json!({ "started_at": at(2), "caller_number": B })).await;
    assert!(fake.take_sent().is_empty());

    // dev の着信では知らせない。名前の行が消え、本番の着信が来れば知らせる
    let uri = format!("{CALLS}/{id}");
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    let other = tenant().await;
    notice_member(
        other,
        notify_group(other, NOTICE_GROUP).await,
        "u-dev",
        true,
    )
    .await;
    let dev = json!({ "started_at": at(3), "caller_number": B });
    let got = call_with(&app, "POST", CALLS, Some(other), DEV_SEAT, Some(dev)).await;
    assert_eq!(got.status, 201);
    assert!(fake.take_sent().is_empty());
    assert_eq!((marked(t).await, marked(other).await), (0, 0));
    post_call(&app, t, json!({ "started_at": at(4), "caller_number": B })).await;
    assert_eq!(
        fake.take_sent(),
        // 前の、名前の行が在る間に来た着信 (2 分) も載る
        [(
            "u-boss".to_owned(),
            notice(
                &format!("12/01 10:04 {B} {IN}\n12/01 10:02 {B} {IN}\n"),
                TO_LINK
            )
        )]
    );

    // 社員を削除したら、その人は結び付いていない
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET deleted_at = now() WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap();
    post_call(&app, t, json!({ "started_at": at(5), "caller_number": A })).await;
    assert_eq!(fake.take_sent().len(), 1);
}

#[tokio::test]
async fn failed_notices_are_retried_and_renumbering_clears_the_mark() {
    let (app, fake) = app_with_owners(owners(&[(A, "u-a"), (B, "u-b")])).await;
    let t = tenant().await;
    let group = notify_group(t, NOTICE_GROUP).await;
    notice_member(t, group, "u-boss", true).await;
    notice_member(t, group, "u-sub", true).await;
    let call = |min: u32, number: &str| json!({ "started_at": at(min), "caller_number": number });

    // 全員に届かなければ印を外す。着信の記録は成功のまま
    *fake.refuse.lock().unwrap() = vec![
        ("u-boss", Err("fetch")),
        ("u-sub", Ok((502, b"secret".to_vec()))),
    ];
    let id = post_call(&app, t, call(0, A)).await;
    assert_eq!(
        app.logs(),
        [
            "tenko: phone call notice failed: lineworks (fetch)",
            "tenko: phone call notice failed: lineworks (status)"
        ]
    );
    assert_eq!(marked(t).await, 0);
    // 次の着信で送り直す。1 人に届けば知らせたことにする
    fake.refuse.lock().unwrap().pop();
    post_call(&app, t, call(1, A)).await;
    let sent = fake.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "u-sub");
    assert_eq!(marked(t).await, 2);
    fake.refuse.lock().unwrap().clear();

    // 手入力の番号を変えたら印が外れ、新しい番号の着信として知らせる。名前・メモだけの書き直しでは外れない
    let uri = format!("{CALLS}/{id}");
    let patch = |body: Value| send(&app, t, "PATCH", &uri, Some(body));
    let mut memo = call(0, A);
    memo["memo"] = json!("用件");
    assert_eq!(patch(memo).await.status, 204);
    assert_eq!(marked(t).await, 2);
    assert!(fake.take_sent().is_empty());
    for (number, label, guide) in [("0300000000", OUT, TO_BOOK), (B, IN, TO_LINK)] {
        assert_eq!(patch(call(0, number)).await.status, 204);
        assert_eq!(marked(t).await, 2);
        let sent = fake.take_sent();
        assert_eq!(sent.len(), 2);
        let line = format!("12/01 10:00 {number} {label}\n");
        assert_eq!(sent[0].1, notice(&line, guide));
    }

    // DB の失敗 (この番号だけ印を付けられなくする) でも、着信は残る
    const STUCK: &str = "08099999999";
    admin()
        .await
        .batch_execute(&format!(
            "ALTER TABLE alc_api.phone_calls ADD CONSTRAINT test_stuck_notice \
             CHECK (caller_number <> '{STUCK}' OR name_notified_at IS NULL) NOT VALID"
        ))
        .await
        .unwrap();
    *fake.answer.lock().unwrap() = owners(&[(STUCK, "u-c")]);
    post_call(&app, t, call(2, STUCK)).await;
    let log = app.logs().pop().unwrap();
    assert!(
        log.starts_with("tenko: phone call notice failed: db ("),
        "{log}"
    );
    assert!(fake.take_sent().is_empty());
    assert_logs_clean(
        &app,
        &[
            A.to_owned(),
            STUCK.to_owned(),
            "u-boss".to_owned(),
            "secret".to_owned(),
            t.to_string(),
        ],
    );
}

#[tokio::test]
async fn calls_tell_whether_the_number_is_in_lineworks() {
    const OUTSIDE: &str = "0300000000";
    let (app, fake) = app_with_owners(Err("fetch")).await;
    let (t, other) = (tenant().await, tenant().await);
    let found = |t: Uuid| {
        let app = &app;
        async move {
            let rows = calls(app, t, "").await;
            rows.iter()
                .map(|c| c["lineworks_match"].clone())
                .collect::<Vec<_>>()
        }
    };
    let answer = |a: Answer| *fake.answer.lock().unwrap() = a;
    let relink = |t: Uuid| {
        let body = json!({ "relink": true });
        let app = &app;
        async move {
            let uri = format!("{CALLS}/history");
            send(app, t, "POST", &uri, Some(body)).await.status
        }
    };
    // 引けなければ付かない。番号の無い着信は聞かない
    let mut ids = Vec::new();
    for (min, number) in [(3, Some(A)), (2, Some(B)), (1, Some(OUTSIDE)), (0, None)] {
        let body = json!({ "started_at": at(min), "caller_number": number });
        ids.push(post_call(&app, t, body).await);
    }
    let theirs = json!({ "started_at": at(0), "caller_number": B });
    post_call(&app, other, theirs).await;
    let null = Value::Null;
    assert_eq!(found(t).await, vec![null.clone(); 4]);

    // 1 人・2 人以上・居ない。別のテナントの同じ番号は変わらない
    let now = owners_and_shared(&[(A, "u-a")], &[B]);
    answer(now.clone());
    assert_eq!(relink(t).await, 200);
    let three = vec![json!("one"), json!("many"), json!("none"), null.clone()];
    assert_eq!(found(t).await, three);
    assert_eq!(found(other).await, vec![null.clone()]);

    // 引けなかった回・持ち主の決まらない理由の分からない古い応答では変えない
    for (a, status) in [(Err("fetch"), 502), (owners(&[(A, "u-a")]), 200)] {
        answer(a);
        assert_eq!(relink(t).await, status);
        assert_eq!(found(t).await, three);
    }
    // 変わったら付け直す。社員と結び付いた着信も同じ
    linked_employee(t, "架空 太郎", "u-a").await;
    answer(owners_and_shared(&[(A, "u-a"), (B, "u-b")], &[OUTSIDE]));
    assert_eq!(relink(t).await, 200);
    let next = vec![json!("one"), json!("one"), json!("many"), null.clone()];
    assert_eq!(found(t).await, next);

    // 名前だけの書き直しでは変わらず、番号を変えたら外れる。消したら値も残らない
    answer(Err("fetch"));
    let uri = |i: usize| format!("{CALLS}/{}", ids[i]);
    for (number, want) in [(B, json!("one")), ("0311111111", null.clone())] {
        let body = json!({ "started_at": at(2), "caller_number": number, "memo": "用件" });
        let got = send(&app, t, "PATCH", &uri(1), Some(body)).await;
        assert_eq!(got.status, 204);
        assert_eq!(found(t).await[1], want);
    }
    assert_eq!(send(&app, t, "DELETE", &uri(2), None).await.status, 204);
    let left: Vec<Option<String>> = admin()
        .await
        .query(
            "SELECT lineworks_match FROM alc_api.phone_calls WHERE tenant_id = $1 AND deleted_at IS NOT NULL",
            &[&t],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(left, [None]);
    let secrets = [A, B, OUTSIDE, "u-a", "架空"].map(str::to_owned);
    assert_logs_clean(&app, &secrets);
}

#[tokio::test]
async fn shared_numbers_are_noticed_as_such_even_if_the_match_is_not_saved() {
    let (app, fake) = app_with_owners(owners_and_shared(&[], &[B])).await;
    let t = tenant().await;
    notice_member(t, notify_group(t, NOTICE_GROUP).await, "u-boss", true).await;
    const SHARED: &str = "(LINE WORKS で 2 人以上が同じ番号)";
    const TO_FIX: &str = "\nLINE WORKS の番号を 1 人だけに直すと、社員と結び付けられます";
    post_call(&app, t, json!({ "started_at": at(0), "caller_number": B })).await;
    let line = format!("12/01 10:00 {B} {SHARED}\n");
    assert_eq!(fake.take_sent()[0].1, notice(&line, TO_FIX));
    assert_eq!(calls(&app, t, "").await[0]["lineworks_match"], "many");

    // 残せなくても (この番号だけ付けられなくする)、着信の記録と知らせは変わらない
    const STUCK: &str = "08088888888";
    admin()
        .await
        .batch_execute(&format!(
            "ALTER TABLE alc_api.phone_calls ADD CONSTRAINT test_stuck_match \
             CHECK (caller_number <> '{STUCK}' OR lineworks_match IS NULL) NOT VALID"
        ))
        .await
        .unwrap();
    post_call(
        &app,
        t,
        json!({ "started_at": at(1), "caller_number": STUCK }),
    )
    .await;
    let line = format!("12/01 10:01 {STUCK} {OUT}\n");
    assert_eq!(fake.take_sent()[0].1, notice(&line, TO_BOOK));
    let logs = app.logs();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].starts_with("tenko: phone call lineworks match failed: db ("));
}

// ---- 平日の朝のまとめ ----

/// 時刻を `now` にした状態 (まとめは `AppState` を受ける)
fn digest_state(app: &App, fake: &Arc<FakeOwners>, now: &str) -> tenko::AppState {
    let ms = now
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap()
        .timestamp_millis();
    let logs = app.logs.clone();
    tenko::AppState {
        pg: app.pg.clone(),
        log: Arc::new(move |m: &str| logs.lock().unwrap().push(m.to_owned())),
        clock: Arc::new(move || ms),
        outbox: app.outbox.clone(),
        files: None,
        phone_owners: Some(fake.clone()),
    }
}

/// 2026-12-21 (月) 07:00 日本時間
const MONDAY: &str = "2026-12-20T22:00:00Z";

#[tokio::test]
async fn digest_lists_unregistered_calls_since_the_last_weekday() {
    let (app, fake) = app_with_owners(owners_and_shared(&[(B, "u-b")], &[])).await;
    let t = tenant().await;
    const OUTSIDE: &str = "0300000000";
    const BOOKED: &str = "0311112222";
    linked_employee(t, "架空 太郎", "u-a").await;
    let phone = format!("/api/tenko/phone-call-phones/{MAC}");
    let name = json!({ "name": "架空 本社" });
    assert_eq!(send(&app, t, "PUT", &phone, Some(name)).await.status, 204);
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.phone_book (tenant_id, number, name) VALUES ($1, $2, '架空 商店')",
            &[&t, &BOOKED],
        )
        .await
        .unwrap();
    let call = |at: &str, number: Option<&str>| json!({ "started_at": at, "phone_mac": MAC, "caller_number": number });
    for (at, number) in [
        ("2026-12-17T14:59:59Z", Some("0399990001")), // 木 23:59:59
        ("2026-12-17T15:00:00Z", Some(OUTSIDE)),      // 金 0:00
        ("2026-12-19T01:00:00Z", Some(OUTSIDE)),      // 土
        ("2026-12-20T14:59:59Z", Some(B)),            // 日 23:59:59
        ("2026-12-20T15:00:00Z", Some("0399990002")), // 月 0:00
        ("2026-12-19T02:00:00Z", Some(BOOKED)),
        ("2026-12-19T03:00:00Z", None),
    ] {
        post_call(&app, t, call(at, number)).await;
    }
    let dev = call("2026-12-19T04:00:00Z", Some("0399990003"));
    let got = call_with(&app, "POST", CALLS, Some(t), DEV_SEAT, Some(dev)).await;
    assert_eq!(got.status, 201);
    let gone = post_call(&app, t, call("2026-12-19T05:00:00Z", Some("0399990004"))).await;
    let uri = format!("{CALLS}/{gone}");
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    // 画面で除外した着信は載せない
    let mut skip = call("2026-12-19T05:30:00Z", Some("0399990005"));
    let uri = format!("{CALLS}/{}", post_call(&app, t, skip.clone()).await);
    skip["tenko_kinds"] = json!(["skip"]);
    assert_eq!(send(&app, t, "PATCH", &uri, Some(skip)).await.status, 204);
    *fake.answer.lock().unwrap() = owners(&[(A, "u-a")]);
    post_call(&app, t, call("2026-12-19T06:00:00Z", Some(A))).await;

    // 宛先が無ければ送らない。宛先だけ在って着信の無いテナントにも送らない
    tenko::phone_digest::run(&digest_state(&app, &fake, MONDAY)).await;
    let quiet = tenant().await;
    notice_member(
        quiet,
        notify_group(quiet, NOTICE_GROUP).await,
        "u-quiet",
        true,
    )
    .await;
    let group = notify_group(t, NOTICE_GROUP).await;
    notice_member(t, group, "u-boss", true).await;
    notice_member(t, group, "u-sub", true).await;
    assert!(fake.take_sent().is_empty());

    // 土日祝は送らない (12/20 = 日)
    let sunday = digest_state(&app, &fake, "2026-12-19T22:00:00Z");
    assert_eq!(tenko::phone_digest::run(&sunday).await, 0);
    assert!(fake.take_sent().is_empty());

    // 月曜は金・土・日の分。番号ごとに 1 行。知らせた印は付けない
    let monday = digest_state(&app, &fake, MONDAY);
    assert!(tenko::phone_digest::run(&monday).await >= 1);
    let text = format!(
        "【未登録の番号の着信】12/18〜12/20\n\
         12/20 23:59 架空 本社 {B} {IN}\n\
         12/19 10:00 架空 本社 {OUTSIDE} 2 回 {OUT}\n{TO_LINK}{TO_BOOK}"
    );
    // 並んで走るほかのテストのテナントの分は見ない
    let mine = |sent: Vec<(String, String)>| {
        sent.into_iter()
            .filter(|(_, text)| text.contains("12/18〜12/20"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        mine(fake.take_sent()),
        [
            ("u-boss".to_owned(), text.clone()),
            ("u-sub".to_owned(), text)
        ]
    );
    assert_eq!(marked(t).await, 0);
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn digest_logs_db_failures_and_goes_on() {
    let (_, fake) = app_with_owners(owners(&[])).await;
    tenant().await;
    // テナントの一覧が引けない
    let broken = build(broken_client().await);
    let state = digest_state(&broken, &fake, MONDAY);
    assert_eq!(tenko::phone_digest::run(&state).await, 0);
    let logs = broken.logs();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].starts_with("tenko: phone digest tenants failed: db ("));
    // テナントの一覧だけ読めるロール: テナントごとの読みが失敗しても止まらない
    const ROLE: &str = "tenko_test_tenants_only";
    function_only_client(ROLE, "list_it_tenko_pending_tenants()").await;
    admin()
        .await
        .batch_execute(&format!("GRANT SELECT ON alc_api.tenants TO {ROLE}"))
        .await
        .unwrap();
    let app = build(client_as(ROLE).await);
    let state = digest_state(&app, &fake, MONDAY);
    assert_eq!(tenko::phone_digest::run(&state).await, 0);
    let logs = app.logs();
    assert!(!logs.is_empty());
    assert!(logs
        .iter()
        .all(|l| l.starts_with("tenko: phone digest failed: db (")));
    assert!(fake.take_sent().is_empty());
}

// ---- 点呼簿の振り分けの実行の記録と、13 時の知らせ ----

const RUNS: &str = "/api/tenko/sheet-runs";

/// `now` に、営業所 `office` の点呼簿の `day` を振り分けたと残す
async fn ran(app: &App, t: Uuid, office: Uuid, now: &str, day: &str, counts: (u16, u16)) {
    let input = tenko::sheet_runs::RunInput {
        office_id: office,
        sheet_date: day.parse().unwrap(),
        auto_count: 3,
        undecided_count: counts.0,
        unknown_count: counts.1,
    };
    let at = now.parse().unwrap();
    let saved = tenko::sheet_runs::save(&mut *app.pg.lock().await, t, input, at).await;
    assert_eq!(saved.unwrap(), 1);
}

#[tokio::test]
async fn sheet_runs_are_kept_per_office_and_day() {
    let (app, _) = app_with_owners(owners(&[])).await;
    let (t, other) = (tenant().await, tenant().await);
    let (a, b) = (office(t, "本社", None).await, office(t, "支店", None).await);
    let list = format!("{RUNS}?from=2026-12-18&to=2026-12-23");
    let body = |office: Uuid, auto: i32, undecided: i32| {
        json!({ "office_id": office, "sheet_date": "2026-12-20", "auto_count": auto,
                "undecided_count": undecided, "unknown_count": 1 })
    };
    // dev 端末は残さない
    let got = call_with(&app, "PUT", RUNS, Some(t), DEV_SEAT, Some(body(a, 9, 9))).await;
    assert_eq!(got.status, 204);
    let none = json!({ "runs": [] });
    assert_eq!(send(&app, t, "GET", &list, None).await.json(), none);
    // 2 回目は上書き。別の営業所の行は変えない
    for (office, auto, undecided) in [(a, 1, 2), (b, 7, 4), (a, 5, 0)] {
        let got = send(&app, t, "PUT", RUNS, Some(body(office, auto, undecided))).await;
        assert_eq!(got.status, 204);
    }
    let runs = send(&app, t, "GET", &list, None).await.json();
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for (office, auto, undecided) in [(a, 5, 0), (b, 7, 4)] {
        let run = runs.iter().find(|r| r["office_id"] == json!(office));
        let mut run = run.unwrap().clone();
        assert!(run["ran_at"].take().is_string());
        let mut want = body(office, auto, undecided);
        want["ran_at"] = json!(null);
        assert_eq!(run, want);
    }
    // 別のテナントからは見えず、よその営業所には残せない。悪い本文・期間
    assert_eq!(send(&app, other, "GET", &list, None).await.json(), none);
    let got = send(&app, other, "PUT", RUNS, Some(body(a, 1, 1))).await;
    assert_eq!(got.status, 404);
    for (method, body, word) in [
        ("PUT", Some(json!({ "auto_count": 1 })), "invalid_body"),
        ("GET", None, "invalid_query"),
    ] {
        let got = send(&app, t, method, RUNS, body).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn missing_sheet_runs_are_noticed_at_one_oclock() {
    let (app, fake) = app_with_owners(owners(&[])).await;
    let t = tenant().await;
    let group = notify_group(t, tenko::sheet_runs::NOTICE_GROUP).await;
    let boss = format!("u-{t}");
    notice_member(t, group, &boss, true).await;
    let (a, b, old) = (
        office(t, "A 本社", None).await,
        office(t, "B 本社", None).await,
        office(t, "C 止まっている", None).await,
    );
    // 2026-12-24 (木) 13:00 に見るのは 12/21〜12/23
    for (office, now, day, counts) in [
        // A: 12/21 は翌日に実行して残り無し、12/22 は当日だけ、12/23 は残り 2 件
        (a, "2026-12-21T15:00:00Z", "2026-12-21", (0, 0)),
        (a, "2026-12-22T14:59:59Z", "2026-12-22", (0, 0)),
        (a, "2026-12-24T00:00:00Z", "2026-12-23", (2, 5)),
        // B は 12/23 から。車両の分からない件数は、一番新しい実行の物
        (b, "2026-12-24T01:00:00Z", "2026-12-23", (0, 1)),
        // 7 日より前から実行していない営業所も、黙らずに載せる
        (old, "2026-12-14T03:00:00Z", "2026-12-13", (9, 9)),
    ] {
        ran(&app, t, office, now, day, counts).await;
    }
    // 並んで走るほかのテストのテナントの分は見ない
    let mine = |sent: Vec<(String, String)>| -> Vec<String> {
        sent.into_iter()
            .filter(|(to, _)| *to == boss)
            .map(|(_, text)| text)
            .collect()
    };
    let at = |now: &str| digest_state(&app, &fake, now);
    assert!(tenko::sheet_runs::run(&at("2026-12-24T04:00:00Z")).await >= 1);
    assert_eq!(
        mine(fake.take_sent()),
        [
            "【点呼簿の振り分け】\n■ A 本社\n12/22 まだ振り分けていません\n12/23 要確認 2 件\n\
          ■ C 止まっている\n12/21 まだ振り分けていません\n12/22 まだ振り分けていません\n12/23 まだ振り分けていません\n\
          ■ 車両の分からない電話\n12/23 要確認 1 件\n\
          運行管理者の画面の「点呼簿 (Excel)」を開いて、振り分けてください"
        ]
    );
    // 日曜・祝日 (2027-01-01) は送らず、土曜は送る
    for (now, n) in [
        ("2026-12-27T04:00:00Z", 0),
        ("2027-01-01T04:00:00Z", 0),
        ("2026-12-26T04:00:00Z", 1),
    ] {
        tenko::sheet_runs::run(&at(now)).await;
        assert_eq!(mine(fake.take_sent()).len(), n, "{now}");
    }
    // 残りが無ければ送らない
    ran(&app, t, a, "2026-12-24T05:00:00Z", "2026-12-22", (0, 0)).await;
    ran(&app, t, a, "2026-12-24T05:00:00Z", "2026-12-23", (0, 0)).await;
    for day in ["2026-12-21", "2026-12-22", "2026-12-23"] {
        ran(&app, t, old, "2026-12-24T05:00:00Z", day, (0, 0)).await;
    }
    tenko::sheet_runs::run(&at("2026-12-24T04:00:00Z")).await;
    assert!(mine(fake.take_sent()).is_empty());
}

/// 画面で営業所を選ばず、記録が 1 件も残っていないときも、残っている電話で知らせる
#[tokio::test]
async fn days_without_any_record_are_noticed_by_the_unmarked_calls() {
    let (app, fake) = app_with_owners(owners(&[])).await;
    let t = tenant().await;
    let group = notify_group(t, tenko::sheet_runs::NOTICE_GROUP).await;
    let boss = format!("u-{t}");
    notice_member(t, group, &boss, true).await;
    let call = |at: &str| json!({ "started_at": at, "phone_mac": MAC, "caller_number": null });
    for at in [
        "2026-12-20T14:59:59Z", // 12/20 は見ない
        "2026-12-21T15:00:00Z", // 12/22 0:00
        "2026-12-22T14:59:59Z", // 12/22 23:59:59
        "2026-12-23T15:00:00Z", // 今日
    ] {
        post_call(&app, t, call(at)).await;
    }
    // 開発用の端末の電話と、印を付けた電話は数えない
    let dev = Some(call("2026-12-21T03:00:00Z"));
    let got = call_with(&app, "POST", CALLS, Some(t), DEV_SEAT, dev).await;
    assert_eq!(got.status, 201);
    let mut marked = call("2026-12-21T04:00:00Z");
    let uri = format!("{CALLS}/{}", post_call(&app, t, marked.clone()).await);
    marked["tenko_kinds"] = json!(["pre"]);
    assert_eq!(send(&app, t, "PATCH", &uri, Some(marked)).await.status, 204);
    // 点呼簿の日付を移した電話は、移した先の日に数える
    let mut moved = call("2026-12-21T16:00:00Z");
    let uri = format!("{CALLS}/{}", post_call(&app, t, moved.clone()).await);
    moved["sheet_date"] = json!("2026-12-23");
    assert_eq!(send(&app, t, "PATCH", &uri, Some(moved)).await.status, 204);

    let mine = |sent: Vec<(String, String)>| -> Vec<String> {
        sent.into_iter()
            .filter(|(to, _)| *to == boss)
            .map(|(_, text)| text)
            .collect()
    };
    let state = digest_state(&app, &fake, "2026-12-24T04:00:00Z");
    tenko::sheet_runs::run(&state).await;
    let text = |days: &str| {
        format!(
            "【点呼簿の振り分け】\n{days}\n\
             運行管理者の画面の「点呼簿 (Excel)」を開いて、振り分けてください"
        )
    };
    assert_eq!(
        mine(fake.take_sent()),
        [text(
            "■ 振り分けの記録がありません\n12/22 まだ振り分けていません (印の無い電話 2 件)\n\
             12/23 まだ振り分けていません (印の無い電話 1 件)"
        )]
    );
    // 「着信の名前なし」だけの人には送らない
    let other = notify_group(t, NOTICE_GROUP).await;
    let outsider = format!("u-other-{t}");
    notice_member(t, other, &outsider, true).await;
    tenko::sheet_runs::run(&state).await;
    assert!(fake.take_sent().iter().all(|(to, _)| *to != outsider));
    // 営業所が使い始めた日からは、営業所ごとの記録で見る
    let a = office(t, "A 本社", None).await;
    ran(&app, t, a, "2026-12-24T01:00:00Z", "2026-12-23", (0, 0)).await;
    tenko::sheet_runs::run(&state).await;
    assert_eq!(
        mine(fake.take_sent()),
        [text(
            "■ 振り分けの記録がありません\n12/22 まだ振り分けていません (印の無い電話 2 件)"
        )]
    );
}

#[tokio::test]
async fn sheet_runs_log_db_failures_and_go_on() {
    let (_, fake) = app_with_owners(owners(&[])).await;
    let t = tenant().await;
    let broken = build(broken_client().await);
    let body = json!({ "office_id": t, "sheet_date": "2026-12-20", "auto_count": 1, "undecided_count": 0, "unknown_count": 0 });
    let list = format!("{RUNS}?from=2026-12-18&to=2026-12-23");
    for (method, uri, body) in [("PUT", RUNS, Some(body)), ("GET", list.as_str(), None)] {
        assert_eq!(send(&broken, t, method, uri, body).await.status, 500);
    }
    const NOON: &str = "2026-12-24T04:00:00Z";
    assert_eq!(
        tenko::sheet_runs::run(&digest_state(&broken, &fake, NOON)).await,
        0
    );
    let logs = broken.logs();
    for (log, stage) in logs
        .iter()
        .zip(["sheet run save", "sheet run list", "sheet run tenants"])
    {
        assert!(
            log.starts_with(&format!("tenko: {stage} failed: db (")),
            "{log}"
        );
    }
    assert_eq!(logs.len(), 3);
    // テナントの一覧だけ読めるロール: テナントごとの読みが失敗しても止まらない
    const ROLE: &str = "tenko_test_tenants_only_runs";
    function_only_client(ROLE, "list_it_tenko_pending_tenants()").await;
    admin()
        .await
        .batch_execute(&format!("GRANT SELECT ON alc_api.tenants TO {ROLE}"))
        .await
        .unwrap();
    let app = build(client_as(ROLE).await);
    assert_eq!(
        tenko::sheet_runs::run(&digest_state(&app, &fake, NOON)).await,
        0
    );
    let logs = app.logs();
    assert!(!logs.is_empty());
    assert!(logs
        .iter()
        .all(|l| l.starts_with("tenko: sheet run notice failed: db (")));
}

// ---- 着信から、番号の持ち主と社員を結び付ける ----

/// 結び付けに使う席 (運行管理者を登録した端末)
const DESK: &[(&str, &str)] = &[
    ("X-Device-Role", "device-tenko-manager"),
    ("X-Device-Id", "desk-1"),
];

async fn exec(sql: &str, args: &[&(dyn tokio_postgres::types::ToSql + Sync)]) {
    admin().await.execute(sql, args).await.unwrap();
}

async fn employee_as(t: Uuid, name: &str, roles: &[&str]) -> Uuid {
    let id = employee(t, name).await;
    exec(
        "UPDATE alc_api.employees SET role = $2 WHERE id = $1",
        &[&id, &roles],
    )
    .await;
    id
}

async fn leave(id: Uuid) {
    exec(
        "UPDATE alc_api.employees SET deleted_at = now() WHERE id = $1",
        &[&id],
    )
    .await;
}

/// 席 desk-1 に運行管理者を登録する
async fn sit(t: Uuid, manager: Uuid) {
    exec(
        "INSERT INTO alc_api.tenko_seat_manager_changes (tenant_id, device_id, employee_id, method) VALUES ($1, 'desk-1', $2, 'code')",
        &[&t, &manager],
    )
    .await;
}

/// 席に運行管理者の居るテナントと、その運行管理者
async fn desk() -> (Uuid, Uuid) {
    let t = tenant().await;
    let manager = employee_as(t, "架空 管理", &["manager"]).await;
    sit(t, manager).await;
    (t, manager)
}

/// 名前付きの、持ち主が 1 人の応答
fn named_owner(number: &str, user_id: &str, name: &str) -> Answer {
    let users = json!([{ "number": number, "user_id": user_id, "name": name }]);
    let body = json!({ "users": users, "shared": [] });
    Ok((200, body.to_string().into_bytes()))
}

async fn call_from(app: &App, t: Uuid, number: Option<&str>) -> String {
    let body = json!({ "started_at": at(0), "caller_number": number });
    let id = post_call(app, t, body).await;
    format!("{CALLS}/{id}")
}

async fn ask_owner(app: &App, t: Uuid, call: &str) -> Got {
    let uri = format!("{call}/lineworks-owner");
    call_with(app, "GET", &uri, Some(t), DESK, None).await
}

async fn link_to(app: &App, t: Uuid, call: &str, employee: Uuid) -> Got {
    let uri = format!("{call}/link");
    let body = json!({ "employee_id": employee });
    call_with(app, "POST", &uri, Some(t), DESK, Some(body)).await
}

fn word(got: &Got) -> (u16, String) {
    let word = got.json()["error"].as_str().unwrap().to_owned();
    (got.status, word)
}

fn says(status: u16, word: &str) -> (u16, String) {
    (status, word.to_owned())
}

/// 社員の設定 (LINE WORKS の userId・名前・本人へ送るか・メール)
type Setting = (Option<String>, Option<String>, bool, Option<String>);

async fn setting(id: Uuid) -> Option<Setting> {
    let sql = "SELECT lineworks_user_id, lineworks_name, notify_self, email FROM alc_api.bp_notify_settings WHERE employee_id = $1";
    let row = admin().await.query_opt(sql, &[&id]).await.unwrap();
    row.map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
}

/// 結び付けた記録 (社員・席・席の運行管理者・ログインの利用者)
type LinkChange = (Uuid, Option<String>, Option<Uuid>, Option<Uuid>);

async fn link_changes(t: Uuid) -> Vec<LinkChange> {
    let sql = "SELECT employee_id, device_id, seat_manager_id, user_id FROM alc_api.bp_notify_link_changes WHERE tenant_id = $1 ORDER BY created_at";
    let rows = admin().await.query(sql, &[&t]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

#[tokio::test]
async fn a_seat_links_the_owner_of_a_call_to_a_driver() {
    let (app, fake) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, manager) = desk().await;
    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    let call = call_from(&app, t, Some(A)).await;

    let got = ask_owner(&app, t, &call).await;
    let unlinked = json!({ "name": "架空 太郎", "linked": false });
    assert_eq!((got.status, got.json()), (200, unlinked));

    let got = link_to(&app, t, &call, driver).await;
    assert_eq!((got.status, got.body.len()), (204, 0));
    let linked = |name: &str| (Some("u-a".to_owned()), Some(name.to_owned()), true, None);
    assert_eq!(setting(driver).await, Some(linked("架空 太郎")));
    let change = (driver, Some("desk-1".to_owned()), Some(manager), None);
    assert_eq!(link_changes(t).await, [change]);
    // その場で着信に名前が付く
    assert_eq!(calls(&app, t, "").await[0]["employee_id"], json!(driver));
    let got = ask_owner(&app, t, &call).await;
    assert_eq!(got.json()["linked"], json!(true));

    // 持ち主が結び付いていれば、同じ社員でも別の社員でも断る。社員が結び付いていても断る
    let other = employee_as(t, "架空 次郎", &[]).await;
    for id in [driver, other] {
        let got = link_to(&app, t, &call, id).await;
        assert_eq!(word(&got), says(409, "lineworks_user_taken"));
    }
    *fake.answer.lock().unwrap() = named_owner(A, "u-b", "架空 花子");
    let got = link_to(&app, t, &call, driver).await;
    assert_eq!(word(&got), says(409, "employee_linked"));
    assert_eq!(setting(driver).await, Some(linked("架空 太郎")));
    assert_eq!(setting(other).await, None);

    // 在る行は、受け取りの設定とメールを変えない。role の無い社員にも結び付けられる。引き直せなくても 204
    exec(
        "INSERT INTO alc_api.bp_notify_settings (tenant_id, employee_id, notify_self, email) VALUES ($1, $2, false, 'x@example.com')",
        &[&t, &other],
    )
    .await;
    assert_eq!(link_to(&app, t, &call, other).await.status, 204);
    let kept = (
        Some("u-b".to_owned()),
        Some("架空 花子".to_owned()),
        false,
        Some("x@example.com".to_owned()),
    );
    assert_eq!(setting(other).await, Some(kept));
    assert_eq!(link_changes(t).await.len(), 2);
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn only_an_admin_login_links_managers() {
    let (app, _) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, seated) = desk().await;
    let call = call_from(&app, t, Some(A)).await;
    for roles in [&["manager"][..], &["driver", "admin"]] {
        let id = employee_as(t, "架空 上司", roles).await;
        let got = link_to(&app, t, &call, id).await;
        assert_eq!(word(&got), says(403, "needs_admin"));
        assert_eq!(setting(id).await, None);
    }
    assert!(link_changes(t).await.is_empty());

    let uri = format!("{call}/link");
    let body = Some(json!({ "employee_id": seated }));
    let got = user(&app, t, "viewer", "POST", &uri, body.clone()).await;
    assert_eq!(word(&got), says(403, "forbidden"));
    let got = user(&app, t, "admin", "POST", &uri, body).await;
    assert_eq!(got.status, 204);
    let changes = link_changes(t).await;
    let [(employee, None, None, Some(_))] = changes[..] else {
        panic!("ログインの記録は利用者だけ: {changes:?}");
    };
    assert_eq!(employee, seated);
}

#[tokio::test]
async fn a_seat_needs_its_current_manager() {
    let (app, _) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let t = tenant().await;
    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    let call = call_from(&app, t, Some(A)).await;
    let refused = |why: &'static str| {
        let (app, call) = (&app, &call);
        async move {
            for got in [
                ask_owner(app, t, call).await,
                link_to(app, t, call, driver).await,
            ] {
                assert_eq!(word(&got), says(403, "no_seat_manager"), "{why}");
            }
        }
    };
    refused("だれも登録していない").await;
    let first = employee_as(t, "架空 一", &["manager"]).await;
    let second = employee_as(t, "架空 二", &["admin"]).await;
    sit(t, first).await;
    sit(t, second).await;
    assert_eq!(ask_owner(&app, t, &call).await.status, 200);
    leave(second).await;
    refused("最新の人が退職した").await;

    let third = employee_as(t, "架空 三", &["manager"]).await;
    sit(t, third).await;
    exec(
        "UPDATE alc_api.employees SET role = ARRAY['driver'] WHERE id = $1",
        &[&third],
    )
    .await;
    refused("運行管理者でなくなった").await;

    // 席の分からない鍵・dev端末・ほかの鍵
    sit(t, first).await;
    let dev = [DESK, &[("X-Device-Dev", "1")]].concat();
    for (headers, want) in [
        (SEAT, "no_seat_manager"),
        (&dev, "forbidden"),
        (&[], "forbidden"),
    ] {
        for (method, tail, body) in [
            ("GET", "lineworks-owner", None),
            ("POST", "link", Some(json!({ "employee_id": driver }))),
        ] {
            let uri = format!("{call}/{tail}");
            let got = call_with(&app, method, &uri, Some(t), headers, body).await;
            assert_eq!(word(&got), says(403, want), "{method}");
        }
    }
    assert_eq!(setting(driver).await, None);
}

/// 番号の持ち主を聞かれている間に、席の運行管理者が退職する
struct LeavesWhileAsked {
    owners: Arc<FakeOwners>,
    manager: Uuid,
}

impl PhoneOwners for LeavesWhileAsked {
    fn post(&self, tenant: String, path: &'static str, body: String) -> BoxFuture<'_, Answer> {
        Box::pin(async move {
            leave(self.manager).await;
            self.owners.post(tenant, path, body).await
        })
    }
}

#[tokio::test]
async fn a_manager_who_leaves_while_asking_cannot_link() {
    let (app, owners) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, manager) = desk().await;
    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    let call = call_from(&app, t, Some(A)).await;
    let asked = owners.asked.lock().unwrap().len();

    let leaves = Arc::new(LeavesWhileAsked {
        owners: owners.clone(),
        manager,
    });
    let app = build_with(rt_client().await, None, Some(leaves));
    let got = link_to(&app, t, &call, driver).await;
    assert_eq!(word(&got), says(403, "no_seat_manager"));
    // 持ち主を聞く所までは進んだ (書く直前の確かめで断った)
    assert_eq!(owners.asked.lock().unwrap().len(), asked + 1);
    assert_eq!(setting(driver).await, None);
    assert!(link_changes(t).await.is_empty());
}

#[tokio::test]
async fn a_link_needs_one_owner_and_a_live_employee() {
    let (app, fake) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, _) = desk().await;
    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    let call = call_from(&app, t, Some(A)).await;

    // 社員: 居ない・退職・別のテナント
    let gone = employee_as(t, "架空 退職", &["driver"]).await;
    leave(gone).await;
    let elsewhere = employee_as(tenant().await, "架空 別", &["driver"]).await;
    for id in [Uuid::new_v4(), gone, elsewhere] {
        let got = link_to(&app, t, &call, id).await;
        assert_eq!(word(&got), says(404, "employee_not_found"));
    }
    let uri = format!("{call}/link");
    let got = call_with(&app, "POST", &uri, Some(t), DESK, Some(json!({}))).await;
    assert_eq!(word(&got), says(400, "invalid_body"));

    // 着信: 番号が無い・在りもしない・id でない・消した
    let silent = call_from(&app, t, None).await;
    let erased = call_from(&app, t, Some(A)).await;
    assert_eq!(send(&app, t, "DELETE", &erased, None).await.status, 204);
    let missing = format!("{CALLS}/{}", Uuid::new_v4());
    for bad in [silent, erased, missing, format!("{CALLS}/x")] {
        for got in [
            ask_owner(&app, t, &bad).await,
            link_to(&app, t, &bad, driver).await,
        ] {
            assert_eq!(word(&got), says(404, "not_found"));
        }
    }

    // 持ち主: 2 人以上・居ない・聞けない
    for (answer, want) in [
        (owners_and_shared(&[], &[A]), says(404, "not_found")),
        (owners_and_shared(&[], &[]), says(404, "not_found")),
        (Ok((502, Vec::new())), says(502, "lineworks_unavailable")),
    ] {
        *fake.answer.lock().unwrap() = answer;
        assert_eq!(word(&ask_owner(&app, t, &call).await), want);
        assert_eq!(word(&link_to(&app, t, &call, driver).await), want);
    }
    let failed = "tenko: phone call owner failed: lineworks (status)";
    assert_eq!(app.logs(), [failed, failed]);
    assert_eq!(setting(driver).await, None);

    // 名前の無い古い応答でも結び付けられる
    *fake.answer.lock().unwrap() = owners(&[(A, "u-a")]);
    let got = ask_owner(&app, t, &call).await;
    assert_eq!(got.json(), json!({ "name": null, "linked": false }));
    assert_eq!(link_to(&app, t, &call, driver).await.status, 204);
}

#[tokio::test]
async fn an_owner_held_by_a_deleted_employee_is_freed() {
    let (app, _) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, _) = desk().await;
    let gone = linked_employee(t, "架空 退職", "u-a").await;
    leave(gone).await;
    let call = call_from(&app, t, Some(A)).await;
    let got = ask_owner(&app, t, &call).await;
    assert_eq!(got.json()["linked"], json!(false));

    // 断ったときは、退職した人の行も変えない
    let busy = linked_employee(t, "架空 済み", "u-z").await;
    let got = link_to(&app, t, &call, busy).await;
    assert_eq!(word(&got), says(409, "employee_linked"));
    assert_eq!(setting(gone).await.unwrap().0.as_deref(), Some("u-a"));

    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    assert_eq!(link_to(&app, t, &call, driver).await.status, 204);
    assert_eq!(setting(gone).await.unwrap().0, None);
    assert_eq!(setting(driver).await.unwrap().0.as_deref(), Some("u-a"));
}

#[tokio::test]
async fn losing_the_race_for_an_owner_writes_nothing() {
    let (app, _) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let (t, _) = desk().await;
    let winner = employee_as(t, "架空 先", &["driver"]).await;
    let loser = employee_as(t, "架空 後", &["driver"]).await;
    let call = call_from(&app, t, Some(A)).await;
    // まだ commit していない結び付き (確かめるときには見えない)
    let other = admin().await;
    other.batch_execute("BEGIN").await.unwrap();
    let sql = "INSERT INTO alc_api.bp_notify_settings (tenant_id, employee_id, lineworks_user_id) VALUES ($1, $2, 'u-a')";
    other.execute(sql, &[&t, &winner]).await.unwrap();
    let commit = async {
        let su = admin().await;
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%SET lineworks_user_id = $3%' AND query NOT LIKE '%pg_stat_activity%')";
        for _ in 0..500 {
            if su.query_one(waiting, &[]).await.unwrap().get(0) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        other.batch_execute("COMMIT").await.unwrap();
    };
    let (got, ()) = tokio::join!(link_to(&app, t, &call, loser), commit);
    assert_eq!(word(&got), says(409, "lineworks_user_taken"));
    assert_eq!(setting(loser).await, None);
    assert!(link_changes(t).await.is_empty());
}

#[tokio::test]
async fn link_db_failures_are_500_with_fixed_words() {
    let (t, _) = desk().await;
    let driver = employee_as(t, "架空 太郎", &["driver"]).await;
    let (app, fake) = app_with_owners(named_owner(A, "u-a", "架空 太郎")).await;
    let call = call_from(&app, t, Some(A)).await;
    let fake: Arc<dyn PhoneOwners> = fake;

    // 着信は読めるが、設定は読めず、社員の行は lock できない
    let app = build_with(client_as(READ_ONLY_ROLE).await, None, Some(fake.clone()));
    let failed = says(500, "internal_error");
    assert_eq!(word(&ask_owner(&app, t, &call).await), failed);
    assert_eq!(word(&link_to(&app, t, &call, driver).await), failed);
    let broken = build_with(broken_client().await, None, Some(fake));
    assert_eq!(word(&ask_owner(&broken, t, &call).await), failed);
    for (app, stages) in [
        (&app, &["phone call owner", "phone call link employee"][..]),
        (&broken, &["phone call owner"]),
    ] {
        let logs = app.logs();
        assert_eq!(logs.len(), stages.len());
        for (log, stage) in logs.iter().zip(stages) {
            let head = format!("tenko: {stage} failed: db (");
            assert!(log.starts_with(&head), "{log}");
        }
        assert_logs_clean(app, &[A.to_owned(), "架空".to_owned(), "u-a".to_owned()]);
    }
}
