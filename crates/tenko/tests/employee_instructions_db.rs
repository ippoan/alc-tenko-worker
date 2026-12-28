//! 乗務員ごとの指示事項 (`/api/tenko/employee-instructions`) を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, broken_client, build, call_role, call_with, client_as, employee, tenant, App, Got,
    READ_ONLY_ROLE,
};
use uuid::Uuid;

const PATH: &str = "/api/tenko/employee-instructions";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];

async fn send(app: &App, t: Uuid, method: &str, path: &str, body: Option<Value>) -> Got {
    call_with(app, method, path, Some(t), SEAT, body).await
}

async fn listed(app: &App, t: Uuid) -> Vec<Value> {
    let got = send(app, t, "GET", PATH, None).await;
    assert_eq!(got.status, 200);
    got.json()["instructions"].as_array().unwrap().clone()
}

/// 一覧の文だけ
async fn texts(app: &App, t: Uuid) -> Vec<String> {
    listed(app, t)
        .await
        .iter()
        .map(|v| v["instruction"].as_str().unwrap().to_owned())
        .collect()
}

fn input(e: Uuid, text: &str, mode: &str, from: Value, to: Value) -> Value {
    json!({ "employee_id": e, "instruction": text, "mode": mode, "starts_on": from, "ends_on": to })
}

async fn add(app: &App, t: Uuid, body: Value) -> Uuid {
    let got = send(app, t, "POST", PATH, Some(body)).await;
    assert_eq!(got.status, 201);
    got.json()["id"].as_str().unwrap().parse().unwrap()
}

async fn sql(q: &str, id: Uuid) {
    admin().await.execute(q, &[&id]).await.unwrap();
}

#[tokio::test]
async fn crud_and_only_upcoming_are_listed() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    let e = employee(t, "架空 一郎").await;
    sql("UPDATE alc_api.employees SET code = '001' WHERE id = $1", e).await;
    assert!(listed(&app, t).await.is_empty());

    // 3 つの出し方。前後の空白を除く。期間でなければ日付は捨てる
    let (from, to) = (json!("2026-01-01"), json!("2999-12-31"));
    let once = add(
        &app,
        t,
        input(e, " 眼鏡を着用 ", "once", from.clone(), to.clone()),
    )
    .await;
    let period = add(
        &app,
        t,
        input(e, "通院後の体調を確認", "period", from.clone(), to.clone()),
    )
    .await;
    let kept = add(
        &app,
        t,
        input(e, "左折に注意", "until_deleted", Value::Null, Value::Null),
    )
    .await;
    let row = |id: Uuid, text: &str, mode: &str, from: Value, to: Value| {
        json!({ "id": id, "employee_id": e, "employee_name": "架空 一郎", "employee_code": "001",
                "instruction": text, "mode": mode, "starts_on": from, "ends_on": to })
    };
    assert_eq!(
        listed(&app, t).await,
        [
            row(once, "眼鏡を着用", "once", Value::Null, Value::Null),
            row(period, "通院後の体調を確認", "period", from, to),
            row(
                kept,
                "左折に注意",
                "until_deleted",
                Value::Null,
                Value::Null
            ),
        ]
    );
    assert!(listed(&app, other).await.is_empty());

    // 使い終わった「1 回だけ」と、期限を過ぎた「期間」は出ない (今日が期限の日ならまだ出る)。使い終わったものは変えも消しもできない
    sql(
        "UPDATE alc_api.tenko_employee_instructions SET used_at = NOW() WHERE id = $1",
        once,
    )
    .await;
    sql("UPDATE alc_api.tenko_employee_instructions SET ends_on = (NOW() AT TIME ZONE 'Asia/Tokyo')::date WHERE id = $1", period).await;
    assert_eq!(texts(&app, t).await, ["通院後の体調を確認", "左折に注意"]);
    sql(
        "UPDATE alc_api.tenko_employee_instructions SET ends_on = ends_on - 1 WHERE id = $1",
        period,
    )
    .await;
    assert_eq!(texts(&app, t).await, ["左折に注意"]);

    // 書き換えると id が新しくなる。無い・使い終わった・別のテナントの登録は 404 で、何も増えない
    let body = || Some(input(e, "右折に注意", "once", Value::Null, Value::Null));
    let path = |id: Uuid| format!("{PATH}/{id}");
    for (tenant, id) in [(t, once), (t, Uuid::new_v4())] {
        let got = send(&app, tenant, "PUT", &path(id), body()).await;
        assert_eq!(
            (got.status, got.json()),
            (404, json!({ "error": "not_found" }))
        );
    }
    assert_eq!(texts(&app, t).await, ["左折に注意"]);
    let got = send(&app, t, "PUT", &path(kept), body()).await;
    assert_eq!(got.status, 200);
    let new: Uuid = got.json()["id"].as_str().unwrap().parse().unwrap();
    assert_ne!(new, kept);
    assert_eq!(texts(&app, t).await, ["右折に注意"]);

    // 消す
    for (tenant, id, status) in [
        (other, new, 404),
        (t, once, 404),
        (t, new, 204),
        (t, new, 404),
    ] {
        assert_eq!(
            send(&app, tenant, "DELETE", &path(id), None).await.status,
            status
        );
    }
    assert!(listed(&app, t).await.is_empty());
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn invalid_input_is_refused() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    let e = employee(t, "架空 二郎").await;
    let theirs = employee(other, "別の 会社").await;
    let retired = employee(t, "架空 退職").await;
    sql(
        "UPDATE alc_api.employees SET retire_date = DATE '2026-01-01' WHERE id = $1",
        retired,
    )
    .await;
    let gone = employee(t, "架空 削除").await;
    sql(
        "UPDATE alc_api.employees SET deleted_at = now() WHERE id = $1",
        gone,
    )
    .await;
    let n = Value::Null;
    let day = |d: &str| json!(d);
    let long = "あ".repeat(500);
    for (body, word) in [
        (json!({}), "invalid_body"),
        (
            input(e, "文", "always", n.clone(), n.clone()),
            "invalid_body",
        ),
        (
            input(e, "文", "period", day("2026-13-01"), day("2026-12-31")),
            "invalid_body",
        ),
        (
            input(e, " \n", "once", n.clone(), n.clone()),
            "invalid_text",
        ),
        (
            input(e, &format!("{long}あ"), "once", n.clone(), n.clone()),
            "invalid_text",
        ),
        (
            input(e, "文", "period", day("2026-12-02"), day("2026-12-01")),
            "invalid_period",
        ),
        (
            input(e, "文", "period", day("2026-12-02"), n.clone()),
            "invalid_period",
        ),
        (
            input(e, "文", "period", n.clone(), day("2026-12-02")),
            "invalid_period",
        ),
        (
            input(theirs, "文", "once", n.clone(), n.clone()),
            "invalid_employee",
        ),
        (
            input(retired, "文", "once", n.clone(), n.clone()),
            "invalid_employee",
        ),
        (
            input(gone, "文", "once", n.clone(), n.clone()),
            "invalid_employee",
        ),
    ] {
        let got = send(&app, t, "POST", PATH, Some(body)).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
    // 500 文字ちょうどと、開始日 = 期限の日は通る
    let id = add(
        &app,
        t,
        input(e, &long, "period", day("2999-01-01"), day("2999-01-01")),
    )
    .await;
    // 書き換えで断っても前の登録は残る
    let got = send(
        &app,
        t,
        "PUT",
        &format!("{PATH}/{id}"),
        Some(input(gone, "文", "once", n.clone(), n)),
    )
    .await;
    assert_eq!(got.status, 400);
    assert_eq!(listed(&app, t).await[0]["id"], json!(id));
}

#[tokio::test]
async fn guarded_and_db_failures_are_500() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "架空 三郎").await;
    let body = || Some(input(e, "文", "once", Value::Null, Value::Null));
    let one = format!("{PATH}/{}", Uuid::new_v4());
    let calls = [
        ("GET", PATH),
        ("POST", PATH),
        ("PUT", one.as_str()),
        ("DELETE", one.as_str()),
    ];
    for (method, path) in calls {
        let b = if matches!(method, "POST" | "PUT") {
            body()
        } else {
            None
        };
        // 運行者端末の鍵・役割の無いログイン
        let kiosk = call_with(
            &app,
            method,
            path,
            Some(t),
            &[("X-Device-Role", "device-kiosk")],
            b.clone(),
        )
        .await;
        assert_eq!(kiosk.status, 403, "{method}");
        assert_eq!(
            call_role(&app, "viewer", method, path, t, b).await.status,
            403,
            "{method}"
        );
    }
    let broken = build(broken_client().await);
    for (method, path) in calls {
        let b = if matches!(method, "POST" | "PUT") {
            body()
        } else {
            None
        };
        assert_eq!(
            send(&broken, t, method, path, b).await.status,
            500,
            "{method}"
        );
    }
    // 読めるが書けないロール
    let read_only = build(client_as(READ_ONLY_ROLE).await);
    assert_eq!(send(&read_only, t, "GET", PATH, None).await.status, 200);
    assert_eq!(send(&read_only, t, "POST", PATH, body()).await.status, 500);
}
