//! 営業所の略称 (`/api/tenko/office-short-names`) と、着信の一覧の `employee_office` を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_role, call_with, client_as, employee,
    tenant, App, Got, READ_ONLY_ROLE,
};
use uuid::Uuid;

const CALLS: &str = "/api/tenko/phone-calls";
const OFFICES: &str = "/api/tenko/office-short-names";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];

async fn send(app: &App, t: Uuid, method: &str, uri: &str, body: Option<Value>) -> Got {
    call_with(app, method, uri, Some(t), SEAT, body).await
}

async fn offices(app: &App, t: Uuid) -> Value {
    let got = send(app, t, "GET", OFFICES, None).await;
    assert_eq!(got.status, 200);
    got.json()["offices"].clone()
}

fn input(code: &str, short_name: &str) -> Value {
    json!({ "source": "ichiban_dept", "code": code, "short_name": short_name })
}

fn office(code: &str, name: Option<&str>, short_name: Option<&str>) -> Value {
    json!({ "source": "ichiban_dept", "code": code, "name": name, "short_name": short_name })
}

/// 部門の付いた社員。`age` = 何分前に更新したか
async fn member(t: Uuid, code: Option<&str>, name: Option<&str>, age: i32) -> Uuid {
    let id = employee(t, "架空 太郎").await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET department_code = $2, department = $3, \
               updated_at = now() - make_interval(mins => $4) WHERE id = $1",
            &[&id, &code, &name, &age],
        )
        .await
        .unwrap();
    id
}

async fn call_of(t: Uuid, employee: Option<Uuid>) -> Uuid {
    admin()
        .await
        .query_one(
            "INSERT INTO alc_api.phone_calls (tenant_id, source, caller_number, started_at, employee_id) \
             VALUES ($1, 'manual', '0300000000', '2026-10-01T09:00:00+09:00', $2) RETURNING id",
            &[&t, &employee],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn short_names_are_kept_by_code_and_shown_on_calls() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    assert_eq!(offices(&app, t).await, json!([]));

    // 同じコードの名前は、新しく更新された社員のもの。名前の無い社員は、名前の在る社員が居なければ出る
    let honsha = member(t, Some("01"), Some("架空本社"), 1).await;
    member(t, Some("01"), Some("架空本社 旧"), 60).await;
    member(t, Some("01"), None, 0).await;
    let branch = member(t, Some("02"), Some("架空支店"), 0).await;
    member(t, Some("03"), None, 0).await;
    let uncoded = member(t, None, Some("コードなし"), 0).await;
    let gone = member(t, Some("04"), Some("架空旧支店"), 0).await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET deleted_at = now() WHERE id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    let theirs = member(other, Some("01"), Some("別の会社"), 0).await;
    let calls = [
        (call_of(t, Some(honsha)).await, "架空本社"),
        (call_of(t, Some(branch)).await, "架空支店"),
        (call_of(t, Some(uncoded)).await, "コードなし"),
        (call_of(t, Some(gone)).await, "架空旧支店"),
    ];
    let nobody = call_of(t, None).await;
    let their_call = call_of(other, Some(theirs)).await;

    // (着信, 略称)。件数と `employee_department` は略称の有無で変わらない
    let shown = |t: Uuid| {
        let app = &app;
        async move {
            let got = send(app, t, "GET", CALLS, None).await;
            assert_eq!(got.status, 200);
            got.json()["calls"].as_array().unwrap().clone()
        }
    };
    let check = |rows: Vec<Value>, want: [Option<&str>; 4]| {
        assert_eq!(rows.len(), 5);
        let row = |id: Uuid| rows.iter().find(|c| c["id"] == json!(id)).unwrap();
        for ((id, department), want) in calls.iter().zip(want) {
            assert_eq!(row(*id)["employee_department"], *department);
            assert_eq!(row(*id)["employee_office"], json!(want), "{department}");
        }
        assert!(row(nobody).get("employee_office").unwrap().is_null());
        assert!(row(nobody)["employee_department"].is_null());
    };
    check(shown(t).await, [None; 4]);
    assert_eq!(
        offices(&app, t).await,
        json!([
            office("01", Some("架空本社"), None),
            office("02", Some("架空支店"), None),
            office("03", None, None),
        ])
    );

    // 別々の部門に同じ略称を付けられる。書き換え・前後の空白・20 文字ちょうど
    let twenty = "あ".repeat(20);
    for (code, name) in [
        ("01", "旧"),
        (" 01 ", " 本 "),
        ("02", "本"),
        ("03", &twenty),
        ("04", "閉"),
    ] {
        let got = send(&app, t, "PUT", OFFICES, Some(input(code, name))).await;
        assert_eq!((got.status, got.body.len()), (204, 0));
    }
    // 同じコードの、デジタコの営業所の略称は混ざらない
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.office_short_names (tenant_id, source, code, short_name) \
             VALUES ($1, 'dtako_office', '01', 'デジ')",
            &[&t],
        )
        .await
        .unwrap();
    assert_eq!(
        offices(&app, t).await,
        json!([
            office("01", Some("架空本社"), Some("本")),
            office("02", Some("架空支店"), Some("本")),
            office("03", None, Some(&twenty)),
        ])
    );
    check(shown(t).await, [Some("本"), Some("本"), None, Some("閉")]);

    // 別のテナントには、同じコードでも出ない
    assert_eq!(
        offices(&app, other).await,
        json!([office("01", Some("別の会社"), None)])
    );
    let rows = shown(other).await;
    assert_eq!((rows.len(), &rows[0]["id"]), (1, &json!(their_call)));
    assert!(rows[0]["employee_office"].is_null());

    // 別のテナントから消しても残り、空で消える。無い略称を消すのも成功
    let erase = Some(input("01", " "));
    assert_eq!(
        send(&app, other, "PUT", OFFICES, erase.clone())
            .await
            .status,
        204
    );
    check(shown(t).await, [Some("本"), Some("本"), None, Some("閉")]);
    for _ in 0..2 {
        assert_eq!(
            send(&app, t, "PUT", OFFICES, erase.clone()).await.status,
            204
        );
        check(shown(t).await, [None, Some("本"), None, Some("閉")]);
    }
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.office_short_names WHERE tenant_id = $1 AND code = '01'",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 1, "デジタコの営業所の行は残る");
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn bad_input_and_other_roles_are_rejected() {
    let app = app().await;
    let t = tenant().await;
    for (method, body) in [("GET", None), ("PUT", Some(input("01", "本")))] {
        let got = call_role(&app, "viewer", method, OFFICES, t, body.clone()).await;
        assert_eq!(got.status, 403, "{method}");
        let kiosk = [("X-Device-Role", "device-kiosk")];
        let got = call_with(&app, method, OFFICES, Some(t), &kiosk, body.clone()).await;
        assert_eq!(got.status, 403, "{method}");
        let got = call_role(&app, "admin", method, OFFICES, t, body).await;
        assert!((200..300).contains(&got.status), "{method}");
    }
    for (body, word) in [
        (
            json!({ "source": "ichiban_dept", "code": "01" }),
            "invalid_body",
        ),
        (
            json!({ "source": "dtako_office", "code": "01", "short_name": "本" }),
            "invalid_source",
        ),
        (input(" ", "本"), "invalid_text"),
        (input("a\u{0}b", "本"), "invalid_text"),
        (input(&"1".repeat(101), "本"), "invalid_text"),
        (input("01", &"あ".repeat(21)), "invalid_text"),
        (input("01", "a\u{0}b"), "invalid_text"),
    ] {
        let got = send(&app, t, "PUT", OFFICES, Some(body)).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
}

#[tokio::test]
async fn failures_use_fixed_words() {
    let t = tenant().await;
    let app = build(client_as(READ_ONLY_ROLE).await);
    for short_name in ["架空", ""] {
        let body = Some(input("0199", short_name));
        assert_eq!(send(&app, t, "PUT", OFFICES, body).await.status, 500);
        let line = app.logs().pop().unwrap();
        assert!(line.starts_with("tenko: office short name save failed: db ("));
    }
    assert_logs_clean(&app, &["架空", "0199"].map(str::to_owned));
    let app = build(broken_client().await);
    assert_eq!(send(&app, t, "GET", OFFICES, None).await.status, 500);
    let line = app.logs().pop().unwrap();
    assert!(line.starts_with("tenko: office short name list failed: db ("));
}
