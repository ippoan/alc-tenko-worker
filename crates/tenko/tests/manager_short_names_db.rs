//! 運行管理者の略称 (`/api/tenko/manager-short-names`) を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_role, call_with, client_as, employee,
    tenant, App, Got, READ_ONLY_ROLE,
};
use uuid::Uuid;

const MANAGERS: &str = "/api/tenko/manager-short-names";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];

async fn send(app: &App, t: Uuid, method: &str, body: Option<Value>) -> Got {
    call_with(app, method, MANAGERS, Some(t), SEAT, body).await
}

async fn managers(app: &App, t: Uuid) -> Value {
    let got = send(app, t, "GET", None).await;
    assert_eq!(got.status, 200);
    got.json()["managers"].clone()
}

fn input(id: Uuid, short_name: &str) -> Value {
    json!({ "employee_id": id, "short_name": short_name })
}

fn manager(id: Uuid, name: &str, short_name: Option<&str>) -> Value {
    json!({ "employee_id": id, "name": name, "short_name": short_name })
}

/// 社員コード・役割・退職日の付いた社員
async fn member(t: Uuid, name: &str, code: Option<&str>, role: &[&str], retired: bool) -> Uuid {
    let id = employee(t, name).await;
    let role: Vec<String> = role.iter().map(|r| r.to_string()).collect();
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET code = $2, role = $3, \
               retire_date = CASE WHEN $4 THEN DATE '2026-01-01' END WHERE id = $1",
            &[&id, &code, &role, &retired],
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn short_names_are_kept_for_managers_only() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    assert_eq!(managers(&app, t).await, json!([]));

    // 社員コードの順。役割に manager を含む在籍の社員だけ
    let second = member(t, "架空 次郎", Some("002"), &["manager"], false).await;
    let first = member(t, "架空 一郎", Some("001"), &["driver", "manager"], false).await;
    let uncoded = member(t, "架空 三郎", None, &["admin", "manager"], false).await;
    let driver = member(t, "架空 運転", Some("003"), &["driver"], false).await;
    let retired = member(t, "架空 退職", Some("004"), &["manager"], true).await;
    let gone = member(t, "架空 削除", Some("005"), &["manager"], false).await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET deleted_at = now() WHERE id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    let theirs = member(other, "別の 管理", Some("001"), &["manager"], false).await;
    assert_eq!(
        managers(&app, t).await,
        json!([
            manager(first, "架空 一郎", None),
            manager(second, "架空 次郎", None),
            manager(uncoded, "架空 三郎", None),
        ])
    );

    // 登録・書き換え・前後の空白・20 文字ちょうど
    let twenty = "あ".repeat(20);
    for (id, name) in [
        (first, "旧"),
        (first, " 一 "),
        (second, "次"),
        (uncoded, twenty.as_str()),
    ] {
        let got = send(&app, t, "PUT", Some(input(id, name))).await;
        assert_eq!((got.status, got.body.len()), (204, 0));
    }
    assert_eq!(
        managers(&app, t).await,
        json!([
            manager(first, "架空 一郎", Some("一")),
            manager(second, "架空 次郎", Some("次")),
            manager(uncoded, "架空 三郎", Some(&twenty)),
        ])
    );

    // 在籍の運行管理者でない人には付けられず、消すこともできない (別のテナント・manager でない・退職・削除・無い社員)
    for id in [theirs, driver, retired, gone, Uuid::new_v4()] {
        for name in ["略", " "] {
            let got = send(&app, t, "PUT", Some(input(id, name))).await;
            assert_eq!(
                (got.status, got.json()),
                (400, json!({ "error": "invalid_employee" }))
            );
        }
    }
    // 別のテナントからは、こちらの運行管理者に付けられない
    let got = send(&app, other, "PUT", Some(input(first, "他"))).await;
    assert_eq!(got.status, 400);
    assert_eq!(
        managers(&app, other).await,
        json!([manager(theirs, "別の 管理", None)])
    );

    // 空で消える。無い略称を消すのも成功
    for _ in 0..2 {
        let got = send(&app, t, "PUT", Some(input(first, " "))).await;
        assert_eq!(got.status, 204);
    }
    assert_eq!(
        managers(&app, t).await,
        json!([
            manager(first, "架空 一郎", None),
            manager(second, "架空 次郎", Some("次")),
            manager(uncoded, "架空 三郎", Some(&twenty)),
        ])
    );
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.manager_short_names WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 2);
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn bad_input_and_other_roles_are_rejected() {
    let app = app().await;
    let t = tenant().await;
    let id = member(t, "架空 管理", Some("001"), &["manager"], false).await;
    for (method, body) in [("GET", None), ("PUT", Some(input(id, "管")))] {
        let got = call_role(&app, "viewer", method, MANAGERS, t, body.clone()).await;
        assert_eq!(got.status, 403, "{method}");
        let kiosk = [("X-Device-Role", "device-kiosk")];
        let got = call_with(&app, method, MANAGERS, Some(t), &kiosk, body.clone()).await;
        assert_eq!(got.status, 403, "{method}");
        let got = call_role(&app, "admin", method, MANAGERS, t, body.clone()).await;
        assert!((200..300).contains(&got.status), "{method}");
        let got = call_role(&app, "manager", method, MANAGERS, t, body).await;
        assert!((200..300).contains(&got.status), "{method}");
    }
    for (body, word) in [
        (json!({ "employee_id": id }), "invalid_body"),
        (
            json!({ "employee_id": "x", "short_name": "管" }),
            "invalid_body",
        ),
        (input(id, &"あ".repeat(21)), "invalid_text"),
        (input(id, "a\u{0}b"), "invalid_text"),
    ] {
        let got = send(&app, t, "PUT", Some(body)).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
}

#[tokio::test]
async fn failures_use_fixed_words() {
    let t = tenant().await;
    let id = member(t, "架空 管理", Some("0199"), &["manager"], false).await;
    let app = build(client_as(READ_ONLY_ROLE).await);
    for short_name in ["架空", ""] {
        let body = Some(input(id, short_name));
        assert_eq!(send(&app, t, "PUT", body).await.status, 500);
        let line = app.logs().pop().unwrap();
        assert!(line.starts_with("tenko: manager short name save failed: db ("));
    }
    assert_logs_clean(&app, &["架空", "0199", &id.to_string()].map(str::to_owned));
    let app = build(broken_client().await);
    assert_eq!(send(&app, t, "GET", None).await.status, 500);
    let line = app.logs().pop().unwrap();
    assert!(line.starts_with("tenko: manager short name list failed: db ("));
}
