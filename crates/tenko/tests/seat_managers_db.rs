//! IT点呼の席の運行管理者の交代の記録 (`/api/tenko/seat-manager-changes`) を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_with, client_as, employee, office,
    tenant, READ_ONLY_ROLE,
};
use uuid::Uuid;

const PATH: &str = "/api/tenko/seat-manager-changes";

/// 役割 (employees.role は TEXT[]) と社員番号を付けた社員
async fn staff(tenant: Uuid, name: &str, code: &str, roles: &[&str], deleted: bool) -> Uuid {
    let id = employee(tenant, name).await;
    let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET role = $2, code = $3, deleted_at = CASE WHEN $4 THEN now() END WHERE id = $1",
            &[&id, &roles, &code, &deleted],
        )
        .await
        .unwrap();
    id
}

async fn seat_device(tenant: Uuid, office: Uuid, device: &str) {
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.tenko_office_devices (tenant_id, office_id, device_id) VALUES ($1, $2, $3)",
            &[&tenant, &office, &device],
        )
        .await
        .unwrap();
}

/// 運行管理者席の鍵として登録を送る
async fn seat_post(
    app: &support::App,
    tenant: Uuid,
    device: Option<&str>,
    dev: bool,
    body: Value,
) -> support::Got {
    let mut h: Vec<(&str, &str)> = vec![("X-Device-Role", "device-tenko-manager")];
    if let Some(d) = device {
        h.push(("X-Device-Id", d));
    }
    if dev {
        h.push(("X-Device-Dev", "1"));
    }
    call_with(app, "POST", PATH, Some(tenant), &h, Some(body)).await
}

async fn as_role(
    app: &support::App,
    role: &str,
    method: &str,
    uri: &str,
    tenant: Uuid,
) -> support::Got {
    let h = [
        ("X-User-ID", Uuid::new_v4().to_string()),
        ("X-User-Email", "seat-test@example.com".to_owned()),
        ("X-User-Role", role.to_owned()),
    ];
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call_with(app, method, uri, Some(tenant), &h, None).await
}

async fn list(app: &support::App, tenant: Uuid, query: &str) -> support::Got {
    as_role(app, "admin", "GET", &format!("{PATH}{query}"), tenant).await
}

async fn count(tenant: Uuid) -> i64 {
    admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.tenko_seat_manager_changes WHERE tenant_id = $1",
            &[&tenant],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn seat_manager_changes_flow() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let a = staff(t, "架空 運行管理者A", "9001", &["manager"], false).await;
    let b = staff(t, "架空 運行管理者B", "9002", &["driver", "admin"], false).await;
    let driver = staff(t, "架空 乗務員", "9003", &["driver"], false).await;
    let gone = staff(t, "架空 退職者", "9004", &["manager"], true).await;
    let stranger = staff(other, "架空 別テナント", "9005", &["manager"], false).await;
    let o1 = office(t, "架空 A営業所", None).await;
    let o2 = office(t, "架空 B営業所", None).await;
    seat_device(t, o1, "seat-1").await;
    seat_device(t, o2, "seat-1").await;

    // 席の鍵でなければ書けない (admin でも)
    let got = as_role(&app, "admin", "POST", PATH, t).await;
    assert_eq!(
        (got.status, got.json()),
        (403, json!({ "error": "forbidden" }))
    );
    // 読めるのは admin だけ (席の鍵・admin 以外の役割は 403)
    let seat = [("X-Device-Role", "device-tenko-manager")];
    let got = call_with(&app, "GET", PATH, Some(t), &seat, None).await;
    assert_eq!(got.status, 403);
    assert_eq!(as_role(&app, "viewer", "GET", PATH, t).await.status, 403);

    // 本文・方法・席の id・社員を検める
    for (device, body, word) in [
        (
            Some("seat-1"),
            json!({ "employee_id": "x" }),
            "invalid_body",
        ),
        (
            Some("seat-1"),
            json!({ "employee_id": a, "method": "password" }),
            "invalid_method",
        ),
        (
            None,
            json!({ "employee_id": a, "method": "code" }),
            "invalid_device",
        ),
        (
            Some("bad id"),
            json!({ "employee_id": a, "method": "code" }),
            "invalid_device",
        ),
        (
            Some("seat-1"),
            json!({ "employee_id": driver, "method": "code" }),
            "invalid_manager",
        ),
        (
            Some("seat-1"),
            json!({ "employee_id": gone, "method": "code" }),
            "invalid_manager",
        ),
        (
            Some("seat-1"),
            json!({ "employee_id": stranger, "method": "code" }),
            "invalid_manager",
        ),
    ] {
        let got = seat_post(&app, t, device, false, body).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
    assert_eq!(count(t).await, 0);

    // 初めての登録 (直前は無し) → 同じ人の登録し直しは書かない → 別の人に交代
    let got = seat_post(
        &app,
        t,
        Some("seat-1"),
        false,
        json!({ "employee_id": a, "method": "code" }),
    )
    .await;
    assert_eq!(
        (got.status, got.json()["changed"].clone()),
        (201, json!(true))
    );
    let got = seat_post(
        &app,
        t,
        Some("seat-1"),
        false,
        json!({ "employee_id": a, "method": "card" }),
    )
    .await;
    assert_eq!((got.status, got.json()), (200, json!({ "changed": false })));
    let got = seat_post(
        &app,
        t,
        Some("seat-1"),
        false,
        json!({ "employee_id": b, "method": "vein" }),
    )
    .await;
    assert_eq!(got.status, 201);
    // 別の席 (営業所の未登録) と dev端末の席
    let got = seat_post(
        &app,
        t,
        Some("seat-2"),
        true,
        json!({ "employee_id": b, "method": "face" }),
    )
    .await;
    assert_eq!(got.status, 201);
    assert_eq!(count(t).await, 3);
    assert_eq!(count(other).await, 0);

    let got = list(&app, t, "").await;
    assert_eq!(got.status, 200);
    let changes = got.json()["changes"].as_array().unwrap().clone();
    assert_eq!(changes.len(), 3);
    let strip = |c: &Value| {
        let mut c = c.clone();
        c.as_object_mut().unwrap().remove("id");
        c.as_object_mut().unwrap().remove("created_at");
        c
    };
    let offices = json!([
        { "id": o1, "name": "架空 A営業所" },
        { "id": o2, "name": "架空 B営業所" },
    ]);
    let seat1: Vec<Value> = changes
        .iter()
        .filter(|c| c["device_id"] == "seat-1")
        .map(strip)
        .collect();
    assert_eq!(
        seat1,
        vec![
            json!({
                "device_id": "seat-1", "offices": offices, "method": "vein", "dev": false,
                "employee": { "id": b, "name": "架空 運行管理者B", "code": "9002" },
                "previous_employee": { "id": a, "name": "架空 運行管理者A", "code": "9001" },
            }),
            json!({
                "device_id": "seat-1", "offices": offices, "method": "code", "dev": false,
                "employee": { "id": a, "name": "架空 運行管理者A", "code": "9001" },
                "previous_employee": null,
            }),
        ]
    );
    let seat2: Vec<Value> = changes
        .iter()
        .filter(|c| c["device_id"] == "seat-2")
        .map(strip)
        .collect();
    assert_eq!(
        seat2,
        vec![json!({
            "device_id": "seat-2", "offices": [], "method": "face", "dev": true,
            "employee": { "id": b, "name": "架空 運行管理者B", "code": "9002" },
            "previous_employee": null,
        })]
    );
    // 別のテナントからは見えない
    assert_eq!(list(&app, other, "").await.json(), json!({ "changes": [] }));
    assert_logs_clean(&app, &[t.to_string(), "架空".to_owned()]);
}

#[tokio::test]
async fn seat_manager_changes_filters() {
    let app = app().await;
    let t = tenant().await;
    let a = staff(t, "架空 運行管理者C", "9101", &["manager"], false).await;
    let b = staff(t, "架空 運行管理者D", "9102", &["manager"], false).await;
    let o1 = office(t, "架空 北営業所", None).await;
    seat_device(t, o1, "seat-n").await;
    for (device, who) in [("seat-n", a), ("seat-n", b), ("seat-s", a)] {
        let got = seat_post(
            &app,
            t,
            Some(device),
            false,
            json!({ "employee_id": who, "method": "code" }),
        )
        .await;
        assert_eq!(got.status, 201);
    }
    let len = |g: support::Got| g.json()["changes"].as_array().unwrap().len();
    assert_eq!(len(list(&app, t, &format!("?office_id={o1}")).await), 2);
    assert_eq!(len(list(&app, t, "?device_id=seat-s").await), 1);
    assert_eq!(len(list(&app, t, "?limit=1").await), 1);
    assert_eq!(
        len(list(
            &app,
            t,
            "?from=2000-01-01T00:00:00Z&to=2999-01-01T00:00:00Z"
        )
        .await),
        3
    );
    assert_eq!(len(list(&app, t, "?from=2999-01-01T00:00:00Z").await), 0);
    assert_eq!(len(list(&app, t, "?to=2000-01-01T00:00:00Z").await), 0);
    for (q, word) in [
        ("?limit=0", "invalid_limit"),
        ("?limit=1001", "invalid_limit"),
        ("?limit=x", "invalid_query"),
        ("?office_id=x", "invalid_query"),
        ("?device_id=a%20b", "invalid_device"),
    ] {
        let got = list(&app, t, q).await;
        assert_eq!(
            (got.status, got.json()),
            (400, json!({ "error": word })),
            "{q}"
        );
    }
}

#[tokio::test]
async fn seat_manager_changes_db_failures() {
    let t = tenant().await;
    let a = staff(t, "架空 運行管理者E", "9201", &["manager"], false).await;

    // 書けないロール → 書き込みは 500 (読みは通る) でログは固定の語
    let app = build(client_as(READ_ONLY_ROLE).await);
    let got = seat_post(
        &app,
        t,
        Some("seat-x"),
        false,
        json!({ "employee_id": a, "method": "code" }),
    )
    .await;
    assert_eq!(got.status, 500);
    assert!(app
        .logs()
        .pop()
        .unwrap()
        .starts_with("tenko: seat manager record failed: db ("));
    assert_logs_clean(&app, &[t.to_string(), a.to_string()]);

    // 切れた接続 → 読みも 500
    let app = build(broken_client().await);
    assert_eq!(list(&app, t, "").await.status, 500);
    assert!(app.logs()[0].starts_with("tenko: seat manager list failed: db ("));
}
