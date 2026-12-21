//! 運行管理者の勤務割 (`/api/tenko/manager-shifts`・`/api/tenko/manager-roster`) を実 DB で通す。値は架空。

mod support;

use serde_json::{json, Value};
use support::{
    admin, app, assert_logs_clean, broken_client, build, call_role, call_with, client_as, employee,
    office, tenant, App, Got, READ_ONLY_ROLE,
};
use uuid::Uuid;

const SHIFTS: &str = "/api/tenko/manager-shifts";
const ROSTER: &str = "/api/tenko/manager-roster";
const SEAT: &[(&str, &str)] = &[("X-Device-Role", "device-tenko-manager")];

async fn send(app: &App, t: Uuid, method: &str, uri: &str, body: Option<Value>) -> Got {
    call_with(app, method, uri, Some(t), SEAT, body).await
}

fn shift_input(office: Uuid, name: &str, start: &str, end: &str, sort: Option<i32>) -> Value {
    let mut v = json!({ "office_id": office, "name": name, "start": start, "end": end });
    if let Some(s) = sort {
        v["sort_order"] = json!(s);
    }
    v
}

/// シフトを 1 つ作って id を返す
async fn make_shift(app: &App, t: Uuid, office: Uuid, name: &str, start: &str, sort: i32) -> Uuid {
    let body = shift_input(office, name, start, "17:00", Some(sort));
    let got = send(app, t, "POST", SHIFTS, Some(body)).await;
    assert_eq!(got.status, 201);
    got.json()["id"].as_str().unwrap().parse().unwrap()
}

/// 社員コード・役割・退職日の付いた社員
async fn member(t: Uuid, name: &str, role: &[&str], retired: bool) -> Uuid {
    let id = employee(t, name).await;
    let role: Vec<String> = role.iter().map(|r| r.to_string()).collect();
    admin()
        .await
        .execute(
            "UPDATE alc_api.employees SET role = $2, \
               retire_date = CASE WHEN $3 THEN DATE '2026-01-01' END WHERE id = $1",
            &[&id, &role, &retired],
        )
        .await
        .unwrap();
    id
}

fn roster_uri(office: Uuid, from: &str, to: &str) -> String {
    format!("{ROSTER}?office_id={office}&from={from}&to={to}")
}

async fn read_roster(app: &App, t: Uuid, office: Uuid, from: &str, to: &str) -> Value {
    let got = send(app, t, "GET", &roster_uri(office, from, to), None).await;
    assert_eq!(got.status, 200);
    got.json()
}

fn write(office: Uuid, dates: &[&str], entries: &[(Uuid, Option<Uuid>)]) -> Value {
    let entries: Vec<Value> = entries
        .iter()
        .map(|(s, e)| json!({ "shift_id": s, "employee_id": e }))
        .collect();
    json!({ "office_id": office, "dates": dates, "entries": entries })
}

fn entry(date: &str, shift: Uuid, employee: Uuid, name: &str, short: Option<&str>) -> Value {
    json!({ "date": date, "shift_id": shift, "employee_id": employee, "name": name, "short_name": short })
}

#[tokio::test]
async fn shifts_are_created_updated_and_deleted() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    // 名称の順を DB の照合順序に頼らないよう、違いを数字に置く (西 → 東)
    let east = office(t, "架空 2 東", None).await;
    let west = office(t, "架空 1 西", None).await;
    admin()
        .await
        .execute(
            "UPDATE alc_api.tenko_offices SET company_name = '架空 グループ' WHERE id = $1",
            &[&west],
        )
        .await
        .unwrap();
    let theirs = office(other, "別の 営業所", None).await;

    let got = send(&app, t, "GET", SHIFTS, None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.json()["shifts"], json!([]));

    // 作る (前後の空白・20 文字ちょうど・順の既定は 0)
    let twenty = "あ".repeat(20);
    let got = send(
        &app,
        t,
        "POST",
        SHIFTS,
        Some(shift_input(east, " 夜 ", "22:00", "06:00", None)),
    )
    .await;
    assert_eq!(got.status, 201);
    let night = got.json();
    let night_id: Uuid = night["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        night,
        json!({ "id": night_id, "office_id": east, "name": "夜", "start": "22:00", "end": "06:00", "sort_order": 0 })
    );
    let day = make_shift(&app, t, east, &twenty, "08:00", 0).await;
    let first = make_shift(&app, t, east, "朝", "05:00", -1).await;
    let wests = make_shift(&app, t, west, "西", "09:30", 0).await;

    // 別のテナントの営業所・営業所なしには作れない
    for body in [
        shift_input(theirs, "他", "08:00", "17:00", None),
        shift_input(Uuid::new_v4(), "無", "08:00", "17:00", None),
        json!({ "name": "無", "start": "08:00", "end": "17:00" }),
    ] {
        let got = send(&app, t, "POST", SHIFTS, Some(body)).await;
        assert_eq!(
            (got.status, got.json()),
            (400, json!({ "error": "invalid_office" }))
        );
    }

    // 書き換え (営業所は変えない。順を送らなければ今のまま)
    let got = send(
        &app,
        t,
        "PUT",
        &format!("{SHIFTS}/{day}"),
        Some(shift_input(west, "日", "08:30", "17:30", None)),
    )
    .await;
    assert_eq!(
        (got.status, got.json()),
        (
            200,
            json!({ "id": day, "office_id": east, "name": "日", "start": "08:30", "end": "17:30", "sort_order": 0 })
        )
    );
    let got = send(
        &app,
        t,
        "PUT",
        &format!("{SHIFTS}/{night_id}"),
        Some(shift_input(east, "夜", "22:00", "06:00", Some(5))),
    )
    .await;
    assert_eq!(got.json()["sort_order"], json!(5));

    // 一覧: 営業所は名称の順、シフトは (営業所, 順, 始まり) の順。別のテナントは出ない
    let got = send(&app, t, "GET", SHIFTS, None).await.json();
    assert_eq!(
        got["offices"],
        json!([
            { "id": west, "name": "架空 1 西", "company_name": "架空 グループ" },
            { "id": east, "name": "架空 2 東", "company_name": null },
        ])
    );
    let mut expect: Vec<(Uuid, Uuid)> =
        vec![(east, first), (east, day), (east, night_id), (west, wests)];
    expect.sort_by_key(|(o, _)| *o);
    let ids: Vec<(Uuid, Uuid)> = got["shifts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["office_id"].as_str().unwrap().parse().unwrap(),
                s["id"].as_str().unwrap().parse().unwrap(),
            )
        })
        .collect();
    assert_eq!(ids, expect);

    // 消す (論理削除)。消したもの・無いもの・別のテナントのものは 404
    let got = send(&app, t, "DELETE", &format!("{SHIFTS}/{first}"), None).await;
    assert_eq!((got.status, got.body.len()), (204, 0));
    let gone: bool = admin()
        .await
        .query_one(
            "SELECT deleted_at IS NOT NULL FROM alc_api.manager_shifts WHERE id = $1",
            &[&first],
        )
        .await
        .unwrap()
        .get(0);
    assert!(gone);
    for id in [first, Uuid::new_v4()] {
        let got = send(&app, t, "DELETE", &format!("{SHIFTS}/{id}"), None).await;
        assert_eq!(got.status, 404);
        let body = shift_input(east, "x", "01:00", "02:00", None);
        let got = send(&app, t, "PUT", &format!("{SHIFTS}/{id}"), Some(body)).await;
        assert_eq!(got.status, 404);
    }
    let got = send(&app, other, "DELETE", &format!("{SHIFTS}/{day}"), None).await;
    assert_eq!(got.status, 404);
    let got = send(&app, t, "DELETE", &format!("{SHIFTS}/x"), None).await;
    assert_eq!(got.status, 404);
    let got = send(&app, t, "GET", SHIFTS, None).await.json();
    assert_eq!(got["shifts"].as_array().unwrap().len(), 3);
    assert_eq!(
        send(&app, other, "GET", SHIFTS, None).await.json(),
        json!({ "offices": [{ "id": theirs, "name": "別の 営業所", "company_name": null }], "shifts": [] })
    );
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn roster_is_written_and_read_per_office() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    let east = office(t, "架空 東", None).await;
    let west = office(t, "架空 西", None).await;
    let theirs_office = office(other, "別の 営業所", None).await;
    let late = make_shift(&app, t, east, "遅", "13:00", 1).await;
    let early = make_shift(&app, t, east, "早", "05:00", 0).await;
    let wests = make_shift(&app, t, west, "西", "08:00", 0).await;
    let theirs_shift = make_shift(&app, other, theirs_office, "他", "08:00", 0).await;
    let ichiro = member(t, "架空 一郎", &["manager"], false).await;
    let jiro = member(t, "架空 次郎", &["driver", "manager"], false).await;
    let theirs = member(other, "別の 管理", &["manager"], false).await;
    let got = call_with(
        &app,
        "PUT",
        "/api/tenko/manager-short-names",
        Some(t),
        SEAT,
        Some(json!({ "employee_id": ichiro, "short_name": "一" })),
    )
    .await;
    assert_eq!(got.status, 204);

    let empty = read_roster(&app, t, east, "2026-12-01", "2026-12-31").await;
    assert_eq!(empty["entries"], json!([]));
    assert_eq!(
        empty["shifts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["id"].clone(), s["deleted"].clone()))
            .collect::<Vec<_>>(),
        vec![(json!(early), json!(false)), (json!(late), json!(false))]
    );

    // 複数の日に入れる (日は重ねて送ってもよい)
    let body = write(
        east,
        &["2026-12-02", "2026-12-01", "2026-12-02"],
        &[(late, Some(jiro)), (early, Some(ichiro))],
    );
    let got = send(&app, t, "PUT", ROSTER, Some(body)).await;
    assert_eq!((got.status, got.body.len()), (204, 0));
    // 別の営業所・別のテナント
    let got = send(
        &app,
        t,
        "PUT",
        ROSTER,
        Some(write(west, &["2026-12-01"], &[(wests, Some(jiro))])),
    )
    .await;
    assert_eq!(got.status, 204);
    let got = send(
        &app,
        other,
        "PUT",
        ROSTER,
        Some(write(
            theirs_office,
            &["2026-12-01"],
            &[(theirs_shift, Some(theirs))],
        )),
    )
    .await;
    assert_eq!(got.status, 204);

    // 書き換え (上書き) と null で消す
    let body = write(east, &["2026-12-02"], &[(late, None), (early, Some(jiro))]);
    assert_eq!(send(&app, t, "PUT", ROSTER, Some(body)).await.status, 204);
    let got = read_roster(&app, t, east, "2026-12-01", "2026-12-31").await;
    assert_eq!(
        got["entries"],
        json!([
            entry("2026-12-01", early, ichiro, "架空 一郎", Some("一")),
            entry("2026-12-01", late, jiro, "架空 次郎", None),
            entry("2026-12-02", early, jiro, "架空 次郎", None),
        ])
    );
    // 期間の外は出ない (1 日だけ)
    let got = read_roster(&app, t, east, "2026-12-02", "2026-12-02").await;
    assert_eq!(got["entries"].as_array().unwrap().len(), 1);

    // 消したシフト: 期間に勤務割があれば deleted: true で出て、無ければ出ない
    let got = send(&app, t, "DELETE", &format!("{SHIFTS}/{late}"), None).await;
    assert_eq!(got.status, 204);
    let got = read_roster(&app, t, east, "2026-12-01", "2026-12-01").await;
    let shifts = got["shifts"].as_array().unwrap();
    assert_eq!(shifts.len(), 2);
    assert_eq!(shifts[1]["id"], json!(late));
    assert_eq!(shifts[1]["deleted"], json!(true));
    assert_eq!(shifts[1]["start"], json!("13:00"));
    assert_eq!(got["entries"].as_array().unwrap().len(), 2);
    let got = read_roster(&app, t, east, "2026-12-02", "2026-12-02").await;
    assert_eq!(got["shifts"].as_array().unwrap().len(), 1);
    // 消したシフトには書けない
    let body = write(east, &["2026-12-03"], &[(late, Some(jiro))]);
    let got = send(&app, t, "PUT", ROSTER, Some(body)).await;
    assert_eq!(
        (got.status, got.json()),
        (400, json!({ "error": "invalid_shift" }))
    );

    // 別の営業所・別のテナントの勤務割は出ない
    let got = read_roster(&app, t, west, "2026-12-01", "2026-12-01").await;
    assert_eq!(
        got["entries"],
        json!([entry("2026-12-01", wests, jiro, "架空 次郎", None)])
    );
    let got = send(
        &app,
        t,
        "GET",
        &roster_uri(theirs_office, "2026-12-01", "2026-12-01"),
        None,
    )
    .await;
    assert_eq!(
        (got.status, got.json()),
        (400, json!({ "error": "invalid_office" }))
    );
    let got = read_roster(&app, other, theirs_office, "2026-12-01", "2026-12-01").await;
    assert_eq!(
        got["entries"],
        json!([entry("2026-12-01", theirs_shift, theirs, "別の 管理", None)])
    );
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn roster_refuses_what_it_cannot_write() {
    let app = app().await;
    let (t, other) = (tenant().await, tenant().await);
    let east = office(t, "架空 東", None).await;
    let west = office(t, "架空 西", None).await;
    let theirs_office = office(other, "別の 営業所", None).await;
    let shift = make_shift(&app, t, east, "日", "08:00", 0).await;
    let wests = make_shift(&app, t, west, "西", "08:00", 0).await;
    let manager = member(t, "架空 管理", &["manager"], false).await;
    let driver = member(t, "架空 運転", &["driver"], false).await;
    let admin_only = member(t, "架空 事務", &["admin"], false).await;
    let retired = member(t, "架空 退職", &["manager"], true).await;
    let theirs = member(other, "別の 管理", &["manager"], false).await;
    let dates: Vec<String> = (1..=63)
        .map(|d| format!("2026-{:02}-{:02}", 1 + (d - 1) / 28, 1 + (d - 1) % 28))
        .collect();
    let dates62: Vec<&str> = dates[..62].iter().map(String::as_str).collect();
    let dates63: Vec<&str> = dates.iter().map(String::as_str).collect();
    let entries21: Vec<(Uuid, Option<Uuid>)> = (0..21).map(|_| (Uuid::new_v4(), None)).collect();
    let cases = [
        (
            write(theirs_office, &["2026-12-01"], &[(shift, None)]),
            "invalid_office",
        ),
        (
            write(Uuid::new_v4(), &["2026-12-01"], &[(shift, None)]),
            "invalid_office",
        ),
        (
            write(east, &["2026-12-01"], &[(wests, None)]),
            "invalid_shift",
        ),
        (
            write(east, &["2026-12-01"], &[(Uuid::new_v4(), None)]),
            "invalid_shift",
        ),
        (
            write(
                east,
                &["2026-12-01"],
                &[(shift, None), (shift, Some(manager))],
            ),
            "invalid_shift",
        ),
        (
            write(east, &["2026-12-01"], &[(shift, Some(driver))]),
            "invalid_employee",
        ),
        (
            write(east, &["2026-12-01"], &[(shift, Some(admin_only))]),
            "invalid_employee",
        ),
        (
            write(east, &["2026-12-01"], &[(shift, Some(retired))]),
            "invalid_employee",
        ),
        (
            write(east, &["2026-12-01"], &[(shift, Some(theirs))]),
            "invalid_employee",
        ),
        (
            write(east, &["2026-12-01"], &[(shift, Some(Uuid::new_v4()))]),
            "invalid_employee",
        ),
        (
            write(east, &["2026-12-1"], &[(shift, None)]),
            "invalid_date",
        ),
        (
            write(east, &["2026-02-30"], &[(shift, None)]),
            "invalid_date",
        ),
        (write(east, &dates63, &[(shift, None)]), "too_many"),
        (write(east, &["2026-12-01"], &entries21), "too_many"),
        (write(east, &[], &[(shift, None)]), "invalid_body"),
        (write(east, &["2026-12-01"], &[]), "invalid_body"),
        (
            json!({ "office_id": east, "dates": ["2026-12-01"] }),
            "invalid_body",
        ),
    ];
    for (body, word) in cases {
        let got = send(&app, t, "PUT", ROSTER, Some(body)).await;
        assert_eq!(
            (got.status, got.json()),
            (400, json!({ "error": word })),
            "{word}"
        );
    }
    // 62 日ちょうどは書ける
    let got = send(
        &app,
        t,
        "PUT",
        ROSTER,
        Some(write(east, &dates62, &[(shift, Some(manager))])),
    )
    .await;
    assert_eq!(got.status, 204);
    let left: i64 = admin()
        .await
        .query_one(
            "SELECT count(*) FROM alc_api.manager_duty_roster WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 62);

    // 読む期間
    for (query, word) in [
        (
            format!("office_id={east}&from=2026-12-02&to=2026-12-01"),
            "invalid_date",
        ),
        (format!("office_id={east}&from=2026-12-01"), "invalid_date"),
        (
            format!("office_id={east}&from=2026-12-01&to=2026-1-2"),
            "invalid_date",
        ),
        (
            format!("office_id={east}&from=2026-01-01&to=2026-03-04"),
            "too_many",
        ),
        (
            "office_id=x&from=2026-12-01&to=2026-12-01".to_owned(),
            "invalid_office",
        ),
        ("from=2026-12-01&to=2026-12-01".to_owned(), "invalid_office"),
        (
            format!("office_id={east}&from=2026-12-01&from=2026-12-02&to=2026-12-03"),
            "invalid_body",
        ),
    ] {
        let got = send(&app, t, "GET", &format!("{ROSTER}?{query}"), None).await;
        assert_eq!(
            (got.status, got.json()),
            (400, json!({ "error": word })),
            "{query}"
        );
    }
    // 62 日ちょうどは読める
    // 62 日ちょうどは読める (書いた 1/1〜1/28・2/1〜2/28・3/1〜3/6 のうち 3/3 まで)
    let got = read_roster(&app, t, east, "2026-01-01", "2026-03-03").await;
    assert_eq!(got["entries"].as_array().unwrap().len(), 59);
}

#[tokio::test]
async fn bad_input_and_other_roles_are_rejected() {
    let app = app().await;
    let t = tenant().await;
    let east = office(t, "架空 東", None).await;
    let shift = make_shift(&app, t, east, "日", "08:00", 0).await;
    let one = format!("{SHIFTS}/{shift}");
    let span = roster_uri(east, "2026-12-01", "2026-12-01");
    let routes = [
        ("GET", SHIFTS.to_owned(), None),
        (
            "POST",
            SHIFTS.to_owned(),
            Some(shift_input(east, "朝", "05:00", "13:00", None)),
        ),
        (
            "PUT",
            one.clone(),
            Some(shift_input(east, "日", "08:00", "17:00", None)),
        ),
        ("GET", span, None),
        (
            "PUT",
            ROSTER.to_owned(),
            Some(write(east, &["2026-12-01"], &[(shift, None)])),
        ),
        ("DELETE", one.clone(), None),
    ];
    for (method, uri, body) in routes {
        let got = call_role(&app, "viewer", method, &uri, t, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {uri}");
        let kiosk = [("X-Device-Role", "device-kiosk")];
        let got = call_with(&app, method, &uri, Some(t), &kiosk, body.clone()).await;
        assert_eq!(got.status, 403, "{method} {uri}");
        let got = call_role(&app, "manager", method, &uri, t, body.clone()).await;
        assert!((200..300).contains(&got.status), "{method} {uri}");
        let got = call_role(&app, "admin", method, &uri, t, body).await;
        assert!(
            (200..300).contains(&got.status) || method == "DELETE",
            "{method} {uri}"
        );
    }
    let other = make_shift(&app, t, east, "夜", "22:00", 0).await;
    for (body, word) in [
        (json!({ "office_id": east, "name": "朝" }), "invalid_body"),
        (
            json!({ "office_id": "x", "name": "朝", "start": "05:00", "end": "13:00" }),
            "invalid_body",
        ),
        (
            shift_input(east, " ", "05:00", "13:00", None),
            "invalid_text",
        ),
        (
            shift_input(east, &"あ".repeat(21), "05:00", "13:00", None),
            "invalid_text",
        ),
        (
            shift_input(east, "a\u{0}b", "05:00", "13:00", None),
            "invalid_text",
        ),
        (
            shift_input(east, "朝", "5:00", "13:00", None),
            "invalid_time",
        ),
        (
            shift_input(east, "朝", "05:00", "24:00", None),
            "invalid_time",
        ),
        (
            shift_input(east, "朝", "05:00", "13:0a", None),
            "invalid_time",
        ),
        (
            shift_input(east, "朝", "05-00", "13:00", None),
            "invalid_time",
        ),
        (
            shift_input(east, "朝", "05:00:00", "13:00", None),
            "invalid_time",
        ),
    ] {
        for (method, uri) in [
            ("POST", SHIFTS.to_owned()),
            ("PUT", format!("{SHIFTS}/{other}")),
        ] {
            let got = send(&app, t, method, &uri, Some(body.clone())).await;
            assert_eq!(
                (got.status, got.json()),
                (400, json!({ "error": word })),
                "{method} {body}"
            );
        }
    }
}

#[tokio::test]
async fn failures_use_fixed_words() {
    let rt = app().await;
    let t = tenant().await;
    let east = office(t, "架空 東", None).await;
    let shift = make_shift(&rt, t, east, "架空", "08:00", 0).await;
    let manager = member(t, "架空 管理", &["manager"], false).await;
    let app = build(client_as(READ_ONLY_ROLE).await);
    let one = format!("{SHIFTS}/{shift}");
    for (method, uri, body, head) in [
        (
            "POST",
            SHIFTS.to_owned(),
            Some(shift_input(east, "架空", "05:00", "13:00", None)),
            "manager shift save",
        ),
        (
            "PUT",
            one.clone(),
            Some(shift_input(east, "架空", "05:00", "13:00", None)),
            "manager shift save",
        ),
        ("DELETE", one.clone(), None, "manager shift delete"),
        (
            "PUT",
            ROSTER.to_owned(),
            Some(write(east, &["2026-12-01"], &[(shift, Some(manager))])),
            "manager roster save",
        ),
    ] {
        assert_eq!(
            send(&app, t, method, &uri, body).await.status,
            500,
            "{method} {uri}"
        );
        let line = app.logs().pop().unwrap();
        assert!(
            line.starts_with(&format!("tenko: {head} failed: db (")),
            "{line}"
        );
    }
    assert_logs_clean(
        &app,
        &[
            "架空",
            &shift.to_string(),
            &manager.to_string(),
            &east.to_string(),
        ]
        .map(str::to_owned),
    );
    let app = build(broken_client().await);
    for (uri, head) in [
        (SHIFTS.to_owned(), "manager shift list"),
        (
            roster_uri(east, "2026-12-01", "2026-12-01"),
            "manager roster list",
        ),
    ] {
        assert_eq!(send(&app, t, "GET", &uri, None).await.status, 500);
        let line = app.logs().pop().unwrap();
        assert!(
            line.starts_with(&format!("tenko: {head} failed: db (")),
            "{line}"
        );
    }
}
