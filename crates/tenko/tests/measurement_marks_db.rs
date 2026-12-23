//! 検知器の測定の印 (`/api/tenko/measurement-marks`) と、測定の頃の車両を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_role, call_with, client_as, employee,
    session, tenant, App, Got, READ_ONLY_ROLE,
};
use uuid::Uuid;

const MARKS: &str = "/api/tenko/measurement-marks";
const LOOKUP: &str = "/api/tenko/measurement-marks/lookup";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];
const DEV_SEAT: &[(&str, &str)] = &[
    ("X-Device-Role", "device-tenko-manager"),
    ("X-Device-Dev", "1"),
];

async fn put(app: &App, t: Uuid, headers: &[(&str, &str)], body: Value) -> Got {
    call_with(app, "PUT", MARKS, Some(t), headers, Some(body)).await
}

async fn mark(app: &App, t: Uuid, body: Value) {
    let got = put(app, t, SEAT, body).await;
    assert_eq!((got.status, got.body.len()), (204, 0));
}

/// 旧検知機の測定の印。`at` = `10/28 06:00:00` (日本時間)
fn legacy(code: &str, at: &str, kinds: &[&str]) -> Value {
    json!({
        "source": "legacy",
        "ref": format!("{code} 2026/{at}"),
        "employee_code": code,
        "measured_at": format!("2026-{}+09:00", at.replace('/', "-").replace(' ', "T")),
        "tenko_kinds": kinds,
    })
}

fn of_session(id: &str, code: Option<&str>, at: &str, kinds: &[&str]) -> Value {
    json!({ "source": "session", "ref": id, "employee_code": code, "measured_at": at, "tenko_kinds": kinds })
}

/// 2026-10-21 から 8 日 (テストの今 = 2026-10-28 10:30 日本時間)
fn ask(rows: Value) -> Value {
    json!({ "from": "2026-10-21T00:00:00+09:00", "to": "2026-10-29T00:00:00+09:00", "rows": rows })
}

async fn lookup(app: &App, t: Uuid, headers: &[(&str, &str)], rows: Value) -> Value {
    let got = call_with(app, "POST", LOOKUP, Some(t), headers, Some(ask(rows))).await;
    assert_eq!(got.status, 200);
    got.json()
}

async fn marks(app: &App, t: Uuid, headers: &[(&str, &str)]) -> Value {
    lookup(app, t, headers, json!([])).await["marks"].clone()
}

async fn vehicles(app: &App, t: Uuid, rows: &[(Option<&str>, &str)]) -> Value {
    let rows: Vec<_> = rows
        .iter()
        .map(|(code, at)| json!({ "employee_code": code, "measured_at": format!("2026-{at}+09:00") }))
        .collect();
    lookup(app, t, SEAT, json!(rows)).await["vehicles"].clone()
}

async fn coded(t: Uuid, name: &str, code: Option<&str>) -> Uuid {
    let id = employee(t, name).await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET code = $2 WHERE id = $1",
            &[&id, &code],
        )
        .await
        .unwrap();
    id
}

/// デジタコの記録 1 行。`at` = `10-28T06:00:00` (日本時間)
async fn log(t: Uuid, at: &str, vehicle: i32, driver: &str) {
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.dtakologs (tenant_id, data_date_time, vehicle_cd, driver_name, vehicle_name) \
             VALUES ($1, $2, $3, $4, $5)",
            &[&t, &format!("2026-{at}+09:00"), &vehicle, &driver, &format!("車両{vehicle}")],
        )
        .await
        .unwrap();
}

fn car(at: &str, vehicle: i32) -> Value {
    json!({ "at": at, "vehicle_name": format!("車両{vehicle}") })
}

#[tokio::test]
async fn marks_are_replaced_and_listed_with_names() {
    let app = app().await;
    let t = tenant().await;
    let taro = coded(t, "架空 太郎", Some("1234")).await;
    let nashi = coded(t, "架空 番号なし", None).await;
    let of_taro = session(t, taro, "IT点呼", "completed", false, None).await;
    let of_nashi = session(t, nashi, "IT点呼", "completed", false, None).await;
    assert_eq!(marks(&app, t, SEAT).await, json!([]));

    // 印は決まった順に揃い、同じ印は 1 つになる。点呼の id は大文字でも同じ測定
    mark(
        &app,
        t,
        legacy("1234", "10/28 06:00:00", &["skip", "post", "pre", "pre"]),
    )
    .await;
    mark(&app, t, legacy("9999", "10/28 05:00:00", &["pre"])).await;
    let upper = of_taro.to_string().to_uppercase();
    let at = "2026-10-28T08:00:00.5+09:00";
    mark(&app, t, of_session(&upper, Some(" 1234 "), at, &["mid"])).await;
    // 社員番号の無い社員も付けられる (名前は点呼の記録から)
    mark(
        &app,
        t,
        of_session(
            &of_nashi.to_string(),
            None,
            "2026-10-28T09:00:00+09:00",
            &["post"],
        ),
    )
    .await;
    let row = |source: &str,
               key: &str,
               code: Option<&str>,
               name: Option<&str>,
               at: &str,
               kinds: &[&str]| {
        json!({ "source": source, "ref": key, "employee_code": code, "employee_name": name,
                "measured_at": at, "tenko_kinds": kinds, "tenko_auto": false, "sheet_date": null, "sheet_vehicle": null, "vehicle": null })
    };
    let unknown = row(
        "legacy",
        "9999 2026/10/28 05:00:00",
        Some("9999"),
        None,
        "2026-10-27T20:00:00Z",
        &["pre"],
    );
    let sessions = [
        row(
            "session",
            &of_taro.to_string(),
            Some("1234"),
            Some("架空 太郎"),
            "2026-10-27T23:00:00.500Z",
            &["mid"],
        ),
        row(
            "session",
            &of_nashi.to_string(),
            None,
            Some("架空 番号なし"),
            "2026-10-28T00:00:00Z",
            &["post"],
        ),
    ];
    let old = |kinds| {
        row(
            "legacy",
            "1234 2026/10/28 06:00:00",
            Some("1234"),
            Some("架空 太郎"),
            "2026-10-27T21:00:00Z",
            kinds,
        )
    };
    assert_eq!(
        marks(&app, t, SEAT).await,
        json!([
            unknown,
            old(&["pre", "post", "skip"]),
            sessions[0],
            sessions[1]
        ])
    );

    // 置き換え・空で行ごと消える・無い印を消すのも成功
    mark(&app, t, legacy("1234", "10/28 06:00:00", &["mid"])).await;
    assert_eq!(marks(&app, t, SEAT).await[1], old(&["mid"]));
    for _ in 0..2 {
        mark(&app, t, legacy("1234", "10/28 06:00:00", &[])).await;
        assert_eq!(
            marks(&app, t, SEAT).await,
            json!([unknown, sessions[0], sessions[1]])
        );
    }
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.tenko_measurement_marks WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 3);

    // 期間の端: from ちょうどは入り、to ちょうどは入らない
    let between = |from: &str, to: &str| json!({ "from": from, "to": to, "rows": [] });
    for (from, to, n) in [
        ("2026-10-28T05:00:00+09:00", "2026-10-28T09:00:00+09:00", 2),
        ("2026-10-28T05:00:01+09:00", "2026-10-28T09:00:01+09:00", 2),
    ] {
        let got = call_with(&app, "POST", LOOKUP, Some(t), SEAT, Some(between(from, to))).await;
        assert_eq!(got.json()["marks"].as_array().unwrap().len(), n, "{from}");
    }
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn sheet_dates_are_set_kept_and_cleared() {
    let app = app().await;
    let t = tenant().await;
    let with = |at: &str, kinds: &[&str], sheet: Option<&str>| {
        let mut body = legacy("1234", at, kinds);
        if let Some(sheet) = sheet {
            body["sheet_date"] = json!(sheet);
        }
        body
    };
    // 載せる日付を付ける → 送らなければ今のまま (印を替えても) → "" で外す (測った日に戻す)
    for (kinds, sheet, want) in [
        (&["post"][..], Some("2026-10-27"), json!("2026-10-27")),
        (&["mid", "post"][..], None, json!("2026-10-27")),
        (&["post"][..], Some(""), json!(null)),
    ] {
        mark(&app, t, with("10/28 06:00:00", kinds, sheet)).await;
        assert_eq!(marks(&app, t, SEAT).await[0]["sheet_date"], want);
    }
    // 新しい印にも最初から付けられる
    mark(
        &app,
        t,
        with("10/28 07:00:00", &["pre"], Some("2026-10-29")),
    )
    .await;
    assert_eq!(
        marks(&app, t, SEAT).await[1]["sheet_date"],
        json!("2026-10-29")
    );
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn picked_vehicles_stay_without_marks() {
    let app = app().await;
    let t = tenant().await;
    // (印, 自動, 車番) → 残る [印, 自動, 車番] (行が無ければ null)
    for (kinds, auto, vehicle, want) in [
        (&[][..], false, Some("3882"), json!([[], false, "3882"])),
        // 車番だけの行には、自動の印を付けられ、外しても車番は残る
        (&["pre"], true, None, json!([["pre"], true, "3882"])),
        (&[], true, None, json!([[], false, "3882"])),
        (&["pre"], false, None, json!([["pre"], false, "3882"])),
        (&["post"], true, None, json!([["pre"], false, "3882"])),
        (&["pre"], false, Some("56"), json!([["pre"], false, "56"])),
        (&[], false, None, json!([[], false, "56"])),
        (&["pre"], false, Some(""), json!([["pre"], false, null])),
        (&["pre"], false, Some("56"), json!([["pre"], false, "56"])),
        // 印も車番も外したら行ごと消える
        (&[], false, Some(""), json!(null)),
    ] {
        let mut body = legacy("12", "10/28 06:00:00", kinds);
        body["tenko_auto"] = json!(auto);
        if let Some(v) = vehicle {
            body["sheet_vehicle"] = json!(v);
        }
        mark(&app, t, body).await;
        let got = marks(&app, t, SEAT).await;
        let row = got
            .get(0)
            .map(|m| json!([m["tenko_kinds"], m["tenko_auto"], m["sheet_vehicle"]]));
        assert_eq!(row.unwrap_or_default(), want);
    }
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn vehicles_come_from_the_nearest_record_of_the_day() {
    let app = app().await;
    let t = tenant().await;
    for (at, vehicle, driver) in [
        // 前の日・次の日の記録のほうが近くても、その日の記録を使う
        ("10-26T23:59:59", 1, "(12)架空 太郎"),
        ("10-27T04:00:00", 2, "(12)架空 太郎"),
        ("10-27T20:00:00", 3, "(12)架空 太郎"),
        ("10-28T00:00:00", 4, "(12)架空 太郎"),
        // 社員番号の一部が同じ別の人・番号の無い名前
        ("10-27T00:30:00", 5, "(123)架空 次郎"),
        ("10-27T00:30:00", 6, "(1)架空 三郎"),
        ("10-27T00:30:00", 7, "架空 (12)"),
        // 同じ時刻に 2 台
        ("10-27T00:40:00", 9, "(45)架空 四郎"),
        ("10-27T00:40:00", 8, "(45)架空 四郎"),
        // 7 日より前 (今 = 10-28 10:30)
        ("10-21T10:00:00", 1, "(12)架空 太郎"),
        ("10-21T11:00:00", 2, "(12)架空 太郎"),
    ] {
        log(t, at, vehicle, driver).await;
    }
    let other = tenant().await;
    log(other, "10-27T00:00:10", 99, "(12)別の会社").await;

    let got = vehicles(
        &app,
        t,
        &[
            (Some("12"), "10-27T00:00:00"),
            (Some("12"), "10-27T12:00:01"),
            (Some("12"), "10-27T23:59:59"),
            (Some("12"), "10-28T09:00:00"),
            (Some("12"), "10-27T00:00:00"),
            (Some("45"), "10-27T09:00:00"),
            (Some("12"), "10-26T06:00:00"),
            (Some("12"), "10-25T06:00:00"),
            (Some("77"), "10-27T06:00:00"),
            (Some(""), "10-27T06:00:00"),
            (None, "10-27T06:00:00"),
            (Some("12"), "10-21T10:29:59"),
            (Some("12"), "10-21T10:30:00"),
        ],
    )
    .await;
    let (early, late) = (
        car("2026-10-26T19:00:00Z", 2),
        car("2026-10-27T11:00:00Z", 3),
    );
    assert_eq!(
        got,
        json!([
            early,
            late,
            late,
            car("2026-10-27T15:00:00Z", 4),
            early,
            car("2026-10-26T15:40:00Z", 8),
            car("2026-10-26T14:59:59Z", 1),
            null,
            null,
            null,
            null,
            null,
            car("2026-10-21T01:00:00Z", 1),
        ])
    );

    // 印の付いた測定にも付く。rows の順はずれない
    mark(&app, t, legacy("12", "10/27 03:00:00", &["pre"])).await;
    let rows = json!([{ "employee_code": "12", "measured_at": "2026-10-28T06:00:00+09:00" }]);
    let got = lookup(&app, t, SEAT, rows).await;
    assert_eq!(got["marks"][0]["vehicle"], early);
    assert_eq!(got["vehicles"], json!([car("2026-10-27T15:00:00Z", 4)]));
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn auto_marks_never_touch_marks_made_by_a_person() {
    let app = app().await;
    let t = tenant().await;
    for (kinds, auto, want) in [
        (&["pre"][..], true, json!([["pre"], true])),
        (&["post"], true, json!([["post"], true])),
        (&[], true, json!(null)),
        (&["pre"], true, json!([["pre"], true])),
        (&["pre"], false, json!([["pre"], false])),
        (&["post"], true, json!([["pre"], false])),
        (&[], true, json!([["pre"], false])),
        (&[], false, json!(null)),
    ] {
        let mut body = legacy("12", "10/28 06:00:00", kinds);
        body["tenko_auto"] = json!(auto);
        mark(&app, t, body).await;
        let got = marks(&app, t, SEAT).await;
        let row = got
            .get(0)
            .map(|m| json!([m["tenko_kinds"], m["tenko_auto"]]));
        assert_eq!(row.unwrap_or_default(), want);
    }
}

#[tokio::test]
async fn other_tenants_and_dev_seats_are_kept_apart() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    coded(t, "架空 太郎", Some("12")).await;
    log(t, "10-28T06:00:00", 1, "(12)架空 太郎").await;
    let input = |kinds| legacy("12", "10/28 06:00:00", kinds);
    mark(&app, t, input(&["pre"])).await;
    let mine = marks(&app, t, SEAT).await;
    assert_eq!(mine[0]["vehicle"], car("2026-10-27T21:00:00Z", 1));

    // 別のテナントからは見えず、同じ鍵で書いても・消しても、こちらの印は変わらない
    let rows = json!([{ "employee_code": "12", "measured_at": "2026-10-28T06:00:00+09:00" }]);
    assert_eq!(
        lookup(&app, other, SEAT, rows).await,
        json!({ "marks": [], "vehicles": [null] })
    );
    mark(&app, other, input(&[])).await;
    assert_eq!(marks(&app, t, SEAT).await, mine);
    mark(&app, other, input(&["post"])).await;
    assert_eq!(marks(&app, t, SEAT).await, mine);
    let theirs = marks(&app, other, SEAT).await;
    assert_eq!(theirs[0]["tenko_kinds"], json!(["post"]));
    assert!(theirs[0]["employee_name"].is_null() && theirs[0]["vehicle"].is_null());

    // dev端末: 本番の印は見えず、上書きも削除もできない
    assert_eq!(marks(&app, t, DEV_SEAT).await, json!([]));
    let got = put(&app, t, DEV_SEAT, input(&["mid"])).await;
    assert_eq!(
        (got.status, got.json()),
        (409, json!({ "error": "conflict" }))
    );
    assert_eq!(put(&app, t, DEV_SEAT, input(&[])).await.status, 204);
    assert_eq!(marks(&app, t, SEAT).await, mine);
    // dev の印は本番に混ざらず、dev の点呼の名前も出る。同じ測定に本番が付けたら本番の印になる
    let hanako = coded(t, "架空 花子", None).await;
    let id = session(t, hanako, "IT点呼", "completed", true, None).await;
    let body = of_session(&id.to_string(), None, "2026-10-28T07:00:00+09:00", &["mid"]);
    for _ in 0..2 {
        assert_eq!(put(&app, t, DEV_SEAT, body.clone()).await.status, 204);
    }
    assert_eq!(marks(&app, t, SEAT).await, mine);
    let dev = marks(&app, t, DEV_SEAT).await;
    assert_eq!(dev.as_array().unwrap().len(), 1);
    assert_eq!(dev[0]["employee_name"], "架空 花子");
    mark(&app, t, body).await;
    assert_eq!(marks(&app, t, SEAT).await.as_array().unwrap().len(), 2);
    assert_eq!(marks(&app, t, DEV_SEAT).await, json!([]));
}

#[tokio::test]
async fn bad_input_and_other_roles_are_rejected() {
    let app = app().await;
    let t = tenant().await;
    let good = legacy("12", "10/28 06:00:00", &["pre"]);
    for (method, uri, body) in [
        ("POST", LOOKUP, ask(json!([]))),
        ("PUT", MARKS, good.clone()),
    ] {
        // 結び付いた社員の無い viewer は通さない (ログインの役割が manager なら通す。phone_calls_db.rs で見る)
        let got = call_role(&app, "viewer", method, uri, t, Some(body.clone())).await;
        assert_eq!(got.status, 403, "{uri} viewer");
        for headers in [&[][..], &[("X-Device-Role", "device-kiosk")]] {
            let got = call_with(&app, method, uri, Some(t), headers, Some(body.clone())).await;
            assert_eq!(got.status, 403, "{uri}");
        }
        let got = call_role(&app, "admin", method, uri, t, Some(body)).await;
        assert!((200..300).contains(&got.status), "{uri}");
    }

    let with = |key: &str, value: Value| {
        let mut body = good.clone();
        body[key] = value;
        body
    };
    let id = Uuid::new_v4().to_string();
    for (body, word) in [
        (json!({}), "invalid_body"),
        // 旧検知機のアルコールの値は、欄としても ref の中でも受けない
        (with("alcohol_value", json!("0.123")), "invalid_body"),
        (
            with("ref", json!("12 2026/10/28 06:00:00 0.123")),
            "invalid_ref",
        ),
        (with("ref", json!("12 2026/10/28 06:00:01")), "invalid_ref"),
        (with("employee_code", json!("13")), "invalid_ref"),
        (with("employee_code", json!(" ")), "invalid_ref"),
        (with("source", json!("session")), "invalid_ref"),
        (with("source", json!("phone")), "invalid_source"),
        (with("employee_code", json!("1".repeat(51))), "invalid_text"),
        (
            with("tenko_kinds", json!(["pre", "other"])),
            "invalid_tenko_kinds",
        ),
        (
            with("sheet_date", json!("2026-02-30")),
            "invalid_sheet_date",
        ),
        (
            with("sheet_vehicle", json!("長崎3882")),
            "invalid_sheet_vehicle",
        ),
        (with("sheet_date", json!("2026-2-3")), "invalid_sheet_date"),
        (
            of_session(&id, Some("a\u{0}b"), "2026-10-28T06:00:00Z", &["pre"]),
            "invalid_text",
        ),
    ] {
        let got = put(&app, t, SEAT, body).await;
        assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
    }

    let row = json!({ "employee_code": "12", "measured_at": "2026-10-28T06:00:00+09:00" });
    let range = |from: &str, to: &str| json!({ "from": from, "to": to, "rows": [] });
    let (start, eight) = ("2026-10-20T00:00:00Z", "2026-10-28T00:00:00Z");
    let mut leaky = row.clone();
    leaky["alcohol_value"] = json!("0.123");
    for (body, want) in [
        (json!({ "from": start, "to": eight }), Err("invalid_body")),
        (ask(json!([leaky])), Err("invalid_body")),
        (range(eight, start), Err("invalid_time")),
        (range(start, "2026-10-28T00:00:01Z"), Err("invalid_time")),
        (range(start, eight), Ok(0)),
        (ask(json!(vec![row.clone(); 501])), Err("invalid_limit")),
        (ask(json!(vec![row; 500])), Ok(500)),
    ] {
        let got = call_with(&app, "POST", LOOKUP, Some(t), SEAT, Some(body)).await;
        match want {
            Ok(n) => assert_eq!(got.json()["vehicles"].as_array().unwrap().len(), n),
            Err(word) => {
                assert_eq!((got.status, got.json()), (400, json!({ "error": word })));
            }
        }
    }
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn failures_use_fixed_words_and_keep_the_marks() {
    let t = tenant().await;
    coded(t, "架空 太郎", Some("1234")).await;
    let input = |kinds| legacy("1234", "10/28 06:00:00", kinds);
    mark(&app().await, t, input(&["pre"])).await;

    // 位置の記録を読めないロール: 印は返り、車両だけが無い
    let app = build(client_as(READ_ONLY_ROLE).await);
    let rows = json!([{ "employee_code": "1234", "measured_at": "2026-10-28T06:00:00+09:00" }]);
    let got = lookup(&app, t, SEAT, rows).await;
    assert_eq!(got["marks"][0]["employee_name"], "架空 太郎");
    assert!(got["marks"][0]["vehicle"].is_null());
    assert_eq!(got["vehicles"], json!([null]));
    let failed = |app: &App, stage: &str| {
        let line = app.logs().pop().unwrap();
        assert!(
            line.starts_with(&format!("tenko: {stage} failed: db (")),
            "{line}"
        );
    };
    failed(&app, "measurement vehicle");
    for kinds in [&["mid"][..], &[]] {
        assert_eq!(put(&app, t, SEAT, input(kinds)).await.status, 500);
        failed(&app, "measurement mark save");
    }
    assert_logs_clean(&app, &["架空", "1234"].map(str::to_owned));

    let app = build(broken_client().await);
    let got = call_with(&app, "POST", LOOKUP, Some(t), SEAT, Some(ask(json!([])))).await;
    assert_eq!(got.status, 500);
    failed(&app, "measurement mark list");
}
