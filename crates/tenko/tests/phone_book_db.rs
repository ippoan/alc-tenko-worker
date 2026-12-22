//! 電話帳 (`/api/tenko/phone-calls/phone-book`) と、着信に足す点呼の印・社員の営業所・電話の時の位置を実 DB で通す。値は架空。

mod support;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, build_with, call_role, call_with,
    client_as, employee, notify_group, rt_client, tenant, App, Got, READ_ONLY_ROLE,
};
use tenko::phone_calls::{degrees, PhoneOwners, BY_PHONE_PATH, NOTICE_GROUP};
use uuid::Uuid;

const CALLS: &str = "/api/tenko/phone-calls";
const BOOK: &str = "/api/tenko/phone-calls/phone-book";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];

async fn send(app: &App, t: Uuid, method: &str, uri: &str, body: Option<Value>) -> Got {
    call_with(app, method, uri, Some(t), SEAT, body).await
}

async fn calls(app: &App, t: Uuid) -> Vec<Value> {
    let got = send(app, t, "GET", CALLS, None).await;
    assert_eq!(got.status, 200);
    got.json()["calls"].as_array().unwrap().clone()
}

/// 電話帳の (番号, 名前)
async fn book(app: &App, t: Uuid) -> Vec<(String, String)> {
    let got = send(app, t, "GET", BOOK, None).await;
    assert_eq!(got.status, 200);
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    got.json()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert!(e["updated_at"].is_string());
            (text(&e["number"]), text(&e["name"]))
        })
        .collect()
}

async fn save(app: &App, t: Uuid, number: &str, name: &str) -> (u16, String) {
    let body = json!({ "number": number, "name": name });
    let got = send(app, t, "POST", BOOK, Some(body)).await;
    (got.status, got.json()["id"].as_str().unwrap().to_owned())
}

/// 手入力の着信 (id)
async fn post_call(app: &App, t: Uuid, body: Value) -> String {
    let got = send(app, t, "POST", CALLS, Some(body)).await;
    assert_eq!(got.status, 201);
    got.json()["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn book_names_appear_on_calls_in_any_number_form() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    // 着信の番号と、揃えた形
    let forms = [
        ("090-0000-0001", "09000000001"),
        ("+819000000001", "09000000001"),
        ("+81-90-0000-0001", "09000000001"),
        ("+8109000000001", "09000000001"),
        ("+81300000001", "0300000001"),
        ("03-0000-0001", "0300000001"),
        // 途中の +81・ほかの国・記号は変えない
        ("1+810", "1+810"),
        ("+12000000001", "+12000000001"),
        ("*31#", "*31#"),
    ];
    for (i, (number, _)) in forms.iter().enumerate() {
        let at = format!("2026-12-01T01:{i:02}:00Z");
        post_call(
            &app,
            t,
            json!({ "started_at": at, "caller_number": number }),
        )
        .await;
    }
    post_call(&app, t, json!({ "started_at": "2026-12-01T02:00:00Z" })).await;
    assert!(calls(&app, t)
        .await
        .iter()
        .all(|c| c["book_name"].is_null()));

    // どの形で登録しても、揃えた 1 行になる
    for (number, dialed) in forms {
        let one = tenant().await;
        assert_eq!(save(&app, one, number, "架空").await.0, 201);
        assert_eq!(book(&app, one).await, [(dialed.into(), "架空".into())]);
    }

    // 登録した後は、過去の着信にも名前が出る。同じ番号なら名前を書き換える
    let (status, id) = save(&app, t, " 090-0000-0001 ", " 架空 商店 ").await;
    assert_eq!(status, 201);
    let (status, landline) = save(&app, t, "+81300000001", "い").await;
    assert_eq!(status, 201);
    assert_eq!(
        save(&app, t, "+819000000001", "あ").await,
        (200, id.clone())
    );
    let a = ("09000000001".to_owned(), "あ".to_owned());
    let i = ("0300000001".to_owned(), "い".to_owned());
    assert_eq!(book(&app, t).await, [a.clone(), i]);
    let rows = calls(&app, t).await;
    for (number, dialed) in forms {
        let want = match dialed {
            "09000000001" => json!("あ"),
            "0300000001" => json!("い"),
            _ => Value::Null,
        };
        let row = rows.iter().find(|c| c["caller_number"] == number).unwrap();
        assert_eq!(row["book_name"], want, "{number}");
        assert_eq!(row["caller_name"], Value::Null);
    }

    // 別のテナントからは見えず、消せない
    assert!(book(&app, other).await.is_empty());
    let uri = format!("{BOOK}/{landline}");
    assert_eq!(send(&app, other, "DELETE", &uri, None).await.status, 404);
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 404);
    assert_eq!(book(&app, t).await, [a]);
    let secrets = ["0000", "架空", "商店"].map(str::to_owned);
    assert_logs_clean(&app, &secrets);
}

#[tokio::test]
async fn book_rejects_bad_input_and_other_roles() {
    let app = app().await;
    let t = tenant().await;
    let id = Uuid::new_v4();
    let entry = format!("{BOOK}/{id}");
    let positions = format!("{CALLS}/{id}/positions");
    let ok = json!({ "number": "110", "name": "x" });
    for (method, u, body) in [
        ("GET", BOOK, None),
        ("POST", BOOK, Some(ok)),
        ("DELETE", entry.as_str(), None),
        ("GET", positions.as_str(), None),
    ] {
        let got = call_role(&app, "viewer", method, u, t, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {u}");
        let kiosk = [("X-Device-Role", "device-kiosk")];
        let got = call_with(&app, method, u, Some(t), &kiosk, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {u}");
        let got = call_role(&app, "admin", method, u, t, body).await;
        assert_ne!(got.status, 403, "{method} {u}");
    }
    let long = |n: usize| "あ".repeat(n);
    for (body, word) in [
        (json!({ "number": "110" }), "invalid_body"),
        (json!({ "number": "", "name": "x" }), "invalid_number"),
        (json!({ "number": "-*#", "name": "x" }), "invalid_number"),
        (
            json!({ "number": "03 0000", "name": "x" }),
            "invalid_number",
        ),
        (
            json!({ "number": "1".repeat(33), "name": "x" }),
            "invalid_number",
        ),
        (json!({ "number": "110", "name": " " }), "invalid_text"),
        (
            json!({ "number": "110", "name": long(101) }),
            "invalid_text",
        ),
        (
            json!({ "number": "110", "name": "a\u{0}b" }),
            "invalid_text",
        ),
    ] {
        let got = send(&app, t, "POST", BOOK, Some(body)).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }
    assert_eq!(save(&app, t, &"1".repeat(32), &long(100)).await.0, 201);
    for (method, u) in [
        ("DELETE", format!("{BOOK}/x")),
        ("GET", format!("{CALLS}/x/positions")),
    ] {
        assert_eq!(send(&app, t, method, &u, None).await.status, 404);
    }
}

#[tokio::test]
async fn tenko_kinds_are_set_by_patch_only_when_sent() {
    let app = app().await;
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let auto = json!({ "phone_mac": "02:00:00:00:00:0a", "started_at": "2026-12-01T01:00:00Z" });
    assert_eq!(send(&app, t, "PUT", &uri, Some(auto)).await.status, 204);
    for (sent, want) in [
        (
            json!({ "tenko_kinds": ["post", "pre", "post"] }),
            json!(["pre", "post"]),
        ),
        (json!({ "memo": "用件" }), json!(["pre", "post"])),
        (json!({ "tenko_kinds": null }), json!(["pre", "post"])),
        (json!({ "tenko_kinds": [] }), json!([])),
        (json!({ "tenko_kinds": ["mid"] }), json!(["mid"])),
        // 「点呼簿に登録しない」も同じ印として残す (alc-migrations 286)
        (json!({ "tenko_kinds": ["skip"] }), json!(["skip"])),
    ] {
        let mut body = sent;
        body["started_at"] = json!("2026-12-01T01:00:00Z");
        assert_eq!(send(&app, t, "PATCH", &uri, Some(body)).await.status, 204);
        assert_eq!(calls(&app, t).await[0]["tenko_kinds"], want);
    }
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT cardinality(tenko_kinds)::bigint FROM alc_api.phone_calls WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
}

#[tokio::test]
async fn auto_kinds_never_touch_marks_made_by_a_person() {
    let app = app().await;
    let t = tenant().await;
    let uri = format!("{CALLS}/{}", Uuid::new_v4());
    let put = json!({ "phone_mac": "02:00:00:00:00:0a", "started_at": "2026-12-01T01:00:00Z" });
    assert_eq!(send(&app, t, "PUT", &uri, Some(put)).await.status, 204);
    for (sent, kinds, auto) in [
        (
            json!({ "tenko_kinds": ["mid"], "tenko_auto": true }),
            json!(["mid"]),
            true,
        ),
        (
            json!({ "tenko_kinds": ["post"], "tenko_auto": true }),
            json!(["post"]),
            true,
        ),
        // 印を送らない書き直しは、自動のまま
        (json!({ "memo": "用件" }), json!(["post"]), true),
        (json!({ "tenko_auto": true }), json!([]), false),
        (
            json!({ "tenko_kinds": ["mid"], "tenko_auto": true }),
            json!(["mid"]),
            true,
        ),
        // 人が付けたら人の印になり、自動では変えない・外さない
        (
            json!({ "tenko_kinds": ["mid"], "memo": "用件" }),
            json!(["mid"]),
            false,
        ),
        (
            json!({ "tenko_kinds": ["pre"], "tenko_auto": true }),
            json!(["mid"]),
            false,
        ),
        (
            json!({ "tenko_kinds": [], "tenko_auto": true }),
            json!(["mid"]),
            false,
        ),
    ] {
        let mut body = sent;
        body["started_at"] = json!("2026-12-01T01:00:00Z");
        assert_eq!(send(&app, t, "PATCH", &uri, Some(body)).await.status, 204);
        let row = &calls(&app, t).await[0];
        assert_eq!(
            (&row["tenko_kinds"], &row["tenko_auto"]),
            (&kinds, &json!(auto))
        );
    }
    // 自動の印は、人が書いたメモを消さない
    assert_eq!(calls(&app, t).await[0]["memo"], "用件");
}

/// 社員番号と営業所の付いた社員
async fn coded_employee(t: Uuid, code: Option<&str>) -> Uuid {
    let id = employee(t, "架空 太郎").await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET code = $2, department = '架空営業所' WHERE id = $1",
            &[&id, &code],
        )
        .await
        .unwrap();
    id
}

/// 社員の決まった着信 (id)
async fn call_of(t: Uuid, employee: Option<Uuid>, at: &str) -> Uuid {
    admin()
        .await
        .query_one(
            "INSERT INTO alc_api.phone_calls (tenant_id, source, caller_number, started_at, employee_id) \
             VALUES ($1, 'manual', '0300000000', $2::text::timestamptz, $3) RETURNING id",
            &[&t, &at, &employee],
        )
        .await
        .unwrap()
        .get(0)
}

/// 位置の記録 (時刻は日本時間の `10-28T09:00:00`)
async fn log(t: Uuid, at: &str, vehicle: i32, driver: &str, (lat, lng): (f64, f64), speed: f32) {
    let gps = lat != 0.0;
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.dtakologs (tenant_id, data_date_time, vehicle_cd, driver_name, \
               gps_latitude, gps_longitude, speed, vehicle_name, state, all_state, address_disp_p, address_disp_c) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, '別の列', $11, $9, $10)",
            &[
                &t,
                &format!("2026-{at}+09:00"),
                &vehicle,
                &driver,
                &lat,
                &lng,
                &speed,
                &format!("車両{vehicle}"),
                &gps.then_some("架空県"),
                &gps.then_some("架空市"),
                &if gps { "運転" } else { "" },
            ],
        )
        .await
        .unwrap();
}

const HERE: (f64, f64) = (32_156_675.0, 130_300_000.0);

#[test]
fn degrees_come_from_degrees_and_minutes() {
    assert!((degrees(32_156_675.0).unwrap() - 32.261_125).abs() < 1e-9);
    assert!((degrees(130_300_000.0).unwrap() - 130.5).abs() < 1e-9);
    assert_eq!(degrees(0.0), None);
}

#[tokio::test]
async fn calls_carry_the_nearest_position_of_the_driver() {
    let app = app().await;
    let t = tenant().await;
    let driver = coded_employee(t, Some("12")).await;
    // テストの今 = 2026-10-28 10:30 (日本時間)
    let nine = call_of(t, Some(driver), "2026-10-28T09:00:00+09:00").await;
    for (at, vehicle, name, gps, speed) in [
        ("10-28T07:59:59", 1, "(12)架空 太郎", HERE, 1.0),
        ("10-28T08:00:00", 1, "(12)架空 太郎", HERE, 2.0),
        ("10-28T08:55:00", 1, "(12)架空 太郎", HERE, 52.5),
        // 同じ近さなら先の行。GPS の無い行も選び、車両は分かる
        ("10-28T09:05:00", 2, "(12)架空 太郎", HERE, 3.0),
        ("10-28T10:00:00", 2, "(12)架空 太郎", (0.0, 0.0), 0.0),
        ("10-28T10:00:01", 2, "(12)架空 太郎", HERE, 4.0),
        // ほかの乗務員・乗務員のない行
        ("10-28T09:00:00", 3, "(123)架空 次郎", HERE, 5.0),
        ("10-28T09:00:01", 3, "架空 (12)", HERE, 6.0),
        ("10-28T09:00:02", 3, "", HERE, 7.0),
    ] {
        log(t, at, vehicle, name, gps, speed).await;
    }
    // 別のテナントの同じ番号の乗務員
    let other = tenant().await;
    log(other, "10-28T09:00:00", 9, "(12)架空 三郎", HERE, 8.0).await;
    // 読めない時刻の行は飛ばす
    log(t, "10-28T09:00:00x", 1, "(12)架空 太郎", HERE, 9.0).await;

    let row = calls(&app, t).await.remove(0);
    assert_eq!(row["employee_department"], "架空営業所");
    assert_eq!(
        row["position"],
        json!({ "at": "2026-10-27T23:55:00Z", "address": "架空県架空市", "speed": 52.5, "vehicle_name": "車両1" })
    );
    let points = |id: Uuid| {
        let uri = format!("{CALLS}/{id}/positions");
        let app = &app;
        async move {
            let got = send(app, t, "GET", &uri, None).await;
            assert_eq!(got.status, 200);
            got.json()["points"].as_array().unwrap().clone()
        }
    };
    let got = points(nine).await;
    let speeds: Vec<_> = got.iter().map(|p| p["speed"].as_f64().unwrap()).collect();
    assert_eq!(speeds, [2.0, 52.5, 3.0, 0.0]);
    assert_eq!(got[0]["state"], "運転");
    assert!((got[0]["latitude"].as_f64().unwrap() - 32.261_125).abs() < 1e-9);
    assert_eq!(
        got[3],
        json!({
            "at": "2026-10-28T01:00:00Z", "latitude": null, "longitude": null, "address": null,
            "speed": 0.0, "state": null, "vehicle_name": "車両2",
        })
    );

    // 近くに GPS の無い行しか無い着信・遠い着信・社員の居ない着信・社員番号の無い社員・7 日より古い着信
    let ten = call_of(t, Some(driver), "2026-10-28T09:59:00+09:00").await;
    let far = call_of(t, Some(driver), "2026-10-28T08:30:00+09:00").await;
    let nobody = call_of(t, None, "2026-10-28T09:00:00+09:00").await;
    let uncoded = coded_employee(t, Some("")).await;
    let uncoded = call_of(t, Some(uncoded), "2026-10-28T09:00:00+09:00").await;
    log(t, "10-21T10:29:00", 1, "(12)架空 太郎", HERE, 1.0).await;
    log(t, "10-21T10:31:00", 1, "(12)架空 太郎", HERE, 2.0).await;
    let old = call_of(t, Some(driver), "2026-10-21T10:29:59+09:00").await;
    let week = call_of(t, Some(driver), "2026-10-21T10:30:00+09:00").await;
    let rows = calls(&app, t).await;
    let position = |id: Uuid| {
        let row = rows.iter().find(|c| c["id"] == json!(id)).unwrap();
        row["position"].clone()
    };
    assert_eq!(
        position(ten),
        json!({ "at": "2026-10-28T01:00:00Z", "address": null, "speed": 0.0, "vehicle_name": "車両2" })
    );
    assert_eq!(position(week)["speed"], 1.0);
    for id in [far, nobody, uncoded, old] {
        assert_eq!(position(id), Value::Null);
    }
    for id in [nobody, uncoded, old] {
        assert!(points(id).await.is_empty());
    }

    // 消した着信・別のテナントの着信・無い着信
    let uri = format!("{CALLS}/{nine}/positions");
    assert_eq!(send(&app, other, "GET", &uri, None).await.status, 404);
    let gone = format!("{CALLS}/{nine}");
    assert_eq!(send(&app, t, "DELETE", &gone, None).await.status, 204);
    assert_eq!(send(&app, t, "GET", &uri, None).await.status, 404);
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn the_list_tells_when_the_logs_were_updated() {
    let app = app().await;
    let t = tenant().await;
    let updated = || async {
        let got = send(&app, t, "GET", CALLS, None).await;
        assert_eq!(got.status, 200);
        got.json()["dtako_updated_at"].clone()
    };
    assert_eq!(updated().await, Value::Null);
    // 日時の無い行だけ
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.dtakologs (tenant_id, data_date_time, vehicle_cd) \
             VALUES ($1, '2020-01-01T00:00:00+09:00', 1)",
            &[&t],
        )
        .await
        .unwrap();
    assert_eq!(updated().await, Value::Null);
    log(t, "10-28T10:20:00", 1, "", HERE, 0.0).await;
    log(t, "10-28T10:10:00", 2, "", HERE, 0.0).await;
    log(tenant().await, "10-28T10:30:00", 1, "", HERE, 0.0).await;
    assert_eq!(updated().await, "2026-10-28T01:20:00Z");
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn failures_use_fixed_words_and_keep_the_list() {
    let t = tenant().await;
    let driver = coded_employee(t, Some("12")).await;
    let id = call_of(t, Some(driver), "2026-10-28T09:00:00+09:00").await;
    // 位置の記録を読めないロール: 一覧は返り、位置だけが無い
    let app = build(client_as(READ_ONLY_ROLE).await);
    let rows = calls(&app, t).await;
    assert_eq!((rows.len(), &rows[0]["position"]), (1, &Value::Null));
    let failed = |stage: &str| {
        let line = app.logs().pop().unwrap();
        assert!(
            line.starts_with(&format!("tenko: {stage} failed: db (")),
            "{line}"
        );
    };
    failed("phone call dtako updated");
    app.logs.lock().unwrap().pop();
    failed("phone call position");
    let body = json!({ "number": "0311111111", "name": "架空" });
    for (method, u, b, stage) in [
        (
            "GET",
            format!("{CALLS}/{id}/positions"),
            None,
            "phone call positions",
        ),
        ("POST", BOOK.to_owned(), Some(body), "phone book save"),
        ("DELETE", format!("{BOOK}/{id}"), None, "phone book delete"),
    ] {
        assert_eq!(send(&app, t, method, &u, b).await.status, 500, "{stage}");
        failed(stage);
    }
    let secrets = ["0311111111", "架空", "0300000000"].map(str::to_owned);
    assert_logs_clean(&app, &secrets);
    let app = build(broken_client().await);
    assert_eq!(send(&app, t, "GET", BOOK, None).await.status, 500);
}

/// 偽の LINE WORKS: どの番号も u-a のものと答え、知らせの数を控える
struct Owner(Mutex<usize>);

impl PhoneOwners for Owner {
    fn post(
        &self,
        _tenant: String,
        path: &'static str,
        body: String,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), &'static str>> {
        let body: Value = serde_json::from_str(&body).unwrap();
        let answer = if path == BY_PHONE_PATH {
            let users: Vec<_> = body["numbers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| json!({ "number": n, "user_id": "u-a" }))
                .collect();
            (200, json!({ "users": users }).to_string().into_bytes())
        } else {
            *self.0.lock().unwrap() += 1;
            (204, Vec::new())
        };
        Box::pin(async move { Ok(answer) })
    }
}

#[tokio::test]
async fn numbers_in_the_book_are_not_noticed() {
    let owner = Arc::new(Owner(Mutex::new(0)));
    let app = build_with(rt_client().await, None, Some(owner.clone()));
    let t = tenant().await;
    let group = notify_group(t, NOTICE_GROUP).await;
    admin()
        .await
        .execute(
            "WITH r AS (INSERT INTO alc_api.notify_recipients (tenant_id, name, provider, lineworks_user_id) \
               VALUES ($1, '受信者', 'lineworks', 'u-boss') RETURNING id) \
             INSERT INTO alc_api.notify_recipient_groups (group_id, recipient_id) SELECT $2, id FROM r",
            &[&t, &group],
        )
        .await
        .unwrap();
    let (_, id) = save(&app, t, "090-0000-0001", "架空").await;
    let call = json!({ "started_at": "2026-12-01T01:00:00Z", "caller_number": "+819000000001" });
    post_call(&app, t, call.clone()).await;
    assert_eq!(*owner.0.lock().unwrap(), 0);
    // 電話帳から消せば知らせる
    let uri = format!("{BOOK}/{id}");
    assert_eq!(send(&app, t, "DELETE", &uri, None).await.status, 204);
    post_call(&app, t, call).await;
    assert_eq!(*owner.0.lock().unwrap(), 1);
}
