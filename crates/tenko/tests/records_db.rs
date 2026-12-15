//! 点呼の記録の一覧・CSV を実 DB で通す (rust-alc-api の tenko_records の要点)。接続は本番の worker と同じ実行用ロール `alc_api_rt`。

mod support;

use serde_json::json;
use support::{admin, app, call, call_dev, call_with, employee, record, session, tenant};

#[tokio::test]
async fn tenant_header_is_required() {
    let app = app().await;
    for uri in [
        "/api/tenko/records",
        "/api/tenko/records/csv",
        "/api/tenko/schedules",
        "/api/tenko/health-baselines",
        "/api/tenko/equipment-failures",
        "/api/tenko/webhooks",
        "/api/tenko/dashboard",
        "/api/tenko/daily-health-status",
        "/api/tenko-call/numbers",
        "/api/tenko-call/drivers",
    ] {
        assert_eq!(
            call(&app, "GET", uri, None, None).await.status,
            401,
            "{uri}"
        );
    }
}

#[tokio::test]
async fn list_filters_and_axis() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let e1 = employee(t, "点呼 一郎").await;
    let e2 = employee(t, "点呼 二郎").await;
    let eo = employee(other, "他社 太郎").await;
    let s1 = session(t, e1, "自動点呼", "completed", false, None).await;
    let s2 = session(t, e2, "自動点呼", "completed", false, None).await;
    let r1 = record(t, s1, e1, "2026-10-01T09:00:00Z", false, &[]).await;
    let r2 = record(
        t,
        s2,
        e2,
        "2026-10-02T09:00:00Z",
        false,
        &[
            ("tenko_type", "'post_operation'"),
            ("status", "'cancelled'"),
        ],
    )
    .await;
    let so = session(other, eo, "自動点呼", "completed", false, None).await;
    record(other, so, eo, "2026-10-03T09:00:00Z", false, &[]).await;
    let sd = session(t, e1, "自動点呼", "completed", true, None).await;
    let rd = record(t, sd, e1, "2026-10-04T09:00:00Z", true, &[]).await;

    let got = call(&app, "GET", "/api/tenko/records", Some(t), None).await;
    assert_eq!(got.status, 200);
    let v = got.json();
    assert_eq!(
        (v["total"].clone(), v["page"].clone(), v["per_page"].clone()),
        (json!(2), json!(1), json!(50))
    );
    let ids: Vec<_> = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!(r2), json!(r1)]);
    let first = &v["records"][0];
    assert_eq!(first["employee_name"], "点呼 太郎");
    assert_eq!(first["manager_judgment"], json!(null));
    assert_eq!(first["manager_judgment_by_name"], json!(null));
    assert!(first.get("manager_judgment_method").is_none());
    assert_eq!(first["record_data"], json!({}));

    let ids = |q: &str| {
        let app = &app;
        let q = q.to_owned();
        async move {
            let v = call(app, "GET", &format!("/api/tenko/records{q}"), Some(t), None)
                .await
                .json();
            v["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(ids(&format!("?employee_id={e1}")).await, vec![json!(r1)]);
    assert_eq!(ids("?tenko_type=post_operation").await, vec![json!(r2)]);
    assert_eq!(ids("?status=completed").await, vec![json!(r1)]);
    assert_eq!(
        ids("?date_from=2026-10-02T00:00:00Z").await,
        vec![json!(r2)]
    );
    assert_eq!(ids("?date_to=2026-10-01T23:00:00Z").await, vec![json!(r1)]);
    let page = call(
        &app,
        "GET",
        "/api/tenko/records?page=2&per_page=1",
        Some(t),
        None,
    )
    .await
    .json();
    assert_eq!(
        (page["records"][0]["id"].clone(), page["total"].clone()),
        (json!(r1), json!(2))
    );

    // dev の軸は dev の行だけ
    let dev = call_dev(&app, "GET", "/api/tenko/records", t).await.json();
    assert_eq!(dev["records"].as_array().unwrap().len(), 1);
    assert_eq!(dev["records"][0]["id"], json!(rd));

    // 不正な問い合わせは 400 (axum の Query)
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/tenko/records?employee_id=x",
            Some(t),
            None
        )
        .await
        .status,
        400
    );
}

#[tokio::test]
async fn csv_reads_judgment_and_rewrites_method() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "点呼 三郎").await;
    let manager = employee(t, "管理 花子").await;
    let s = session(
        t,
        e,
        "IT点呼",
        "completed",
        false,
        Some(("ng", "顔色", "in_person", manager)),
    )
    .await;
    record(
        t,
        s,
        e,
        "2026-10-05T09:00:00Z",
        false,
        &[
            ("tenko_method", "'IT点呼'"),
            ("alcohol_value", "0.05"),
            ("temperature", "36.6"),
            ("systolic", "120"),
            ("report_no_report", "true"),
            (
                "self_declaration",
                r#"'{"illness": true, "fatigue": false}'"#,
            ),
            (
                "safety_judgment",
                r#"'{"status": "fail", "failed_items": ["bp", "temp"], "medical_diffs": {"systolic_diff": 15, "diastolic_diff": -3, "temperature_diff": 0.6}}'"#,
            ),
            ("daily_inspection", r#"'{"tires": "ng"}'"#),
            (
                "record_data",
                r#"'{"carins_cert_no": "C1", "carins_matched_by": "cert_no", "vehicle_number": "品川 100 あ 12-34", "vehicle_number_source": "carins", "resumed_by_name": "再開 太郎", "cancel_reason": "体調不良", "alternative_measure": "別の乗務員に交代"}'"#,
            ),
            ("completed_at", "'2026-10-05T09:01:00Z'"),
        ],
    )
    .await;
    let s2 = session(t, e, "自動点呼", "completed", false, None).await;
    record(t, s2, e, "2026-10-06T09:00:00Z", false, &[]).await;
    // 自動で中止した記録に後から入れた判定 (記録に紐づく判定の表。最新の行が出る)
    let s3 = session(
        t,
        e,
        "自動点呼",
        "cancelled",
        false,
        Some(("ok", "古い列", "it", manager)),
    )
    .await;
    let r3 = record(
        t,
        s3,
        e,
        "2026-10-04T09:00:00Z",
        false,
        &[
            ("status", "'cancelled'"),
            (
                "record_data",
                r#"'{"alternative_measure": "記録時の措置"}'"#,
            ),
        ],
    )
    .await;
    for (j, reason, alt, at) in [
        ("ok", "NULL", "NULL", "2026-10-04T10:00:00Z"),
        (
            "ng",
            "'酒気帯び'",
            "'交代要員を手配'",
            "2026-10-04T11:00:00Z",
        ),
    ] {
        admin()
            .await
            .execute(
                &format!(
                    "INSERT INTO alc_api.tenko_record_judgments (tenant_id, record_id, judgment, reason, \
                     alternative_measure, judged_by, judged_by_name, created_at) \
                     VALUES ($1, $2, '{j}', {reason}, {alt}, $3, '判定時 花子', '{at}')"
                ),
                &[&t, &r3, &manager],
            )
            .await
            .unwrap();
    }

    let got = call(&app, "GET", "/api/tenko/records/csv", Some(t), None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.headers["content-type"], "text/csv; charset=utf-8");
    assert_eq!(
        got.headers["content-disposition"],
        "attachment; filename=\"tenko_records.csv\""
    );
    assert_eq!(&got.body[..3], &[0xEF, 0xBB, 0xBF]);
    let text = String::from_utf8(got.body[3..].to_vec()).unwrap();
    let mut rdr = csv::Reader::from_reader(text.as_bytes());
    assert_eq!(rdr.headers().unwrap().len(), 54);
    assert_eq!(
        rdr.headers()
            .unwrap()
            .iter()
            .skip(44)
            .take(3)
            .collect::<Vec<_>>(),
        ["temperature_diff", "systolic_diff", "diastolic_diff"]
    );
    // 要件 22「最初と最新が残る」(Refs ippoan/alc-app#722): 最初の判定と、最初・最新の判定の時刻
    assert_eq!(
        rdr.headers().unwrap().iter().skip(47).collect::<Vec<_>>(),
        [
            "first_manager_judgment",
            "first_manager_judgment_reason",
            "first_manager_judgment_by_name",
            "first_manager_judged_at",
            "manager_judged_at",
            "bp_measured_at",
            "bp_source"
        ]
    );
    let h = rdr.headers().unwrap().clone();
    assert_eq!(
        h.iter().skip(39).take(5).collect::<Vec<_>>(),
        [
            "vehicle_number",
            "vehicle_number_source",
            "resumed_by_name",
            "cancel_reason",
            "alternative_measure"
        ]
    );
    let rows: Vec<csv::StringRecord> = rdr.records().map(|r| r.unwrap()).collect();
    assert_eq!(rows.len(), 3);
    // 判定の表に行がある記録: 最新の行の判定・理由・氏名・代替措置 (セッションの列・記録時の値より優先)
    assert_eq!(
        (&rows[2][26], &rows[2][27], &rows[2][28], &rows[2][43]),
        ("ng", "酒気帯び", "判定時 花子", "交代要員を手配")
    );
    // 最初の判定 (ok・理由なし) と、最初・最新の時刻
    assert_eq!(
        (
            &rows[2][47],
            &rows[2][48],
            &rows[2][49],
            &rows[2][50],
            &rows[2][51]
        ),
        (
            "ok",
            "",
            "判定時 花子",
            "2026-10-04T10:00:00+00:00",
            "2026-10-04T11:00:00+00:00"
        )
    );
    // 判定の表に行が無い記録は空欄 (220 より前の判定・判定なし)
    assert_eq!((&rows[1][47], &rows[1][50], &rows[1][51]), ("", "", ""));
    // 新しい順。自動点呼は判定なし
    assert_eq!(&rows[0][3], "自動点呼");
    assert_eq!(&rows[0][26], "");
    let r = &rows[1];
    assert_eq!(&r[3], "対面点呼");
    assert_eq!(&r[7], "2026-10-05T09:01:00+00:00");
    assert_eq!(&r[10], "0.05");
    assert_eq!(&r[12], "36.6");
    assert_eq!(&r[13], "120");
    assert_eq!(&r[20], "true");
    assert_eq!((&r[21], &r[22], &r[23]), ("true", "false", ""));
    assert_eq!((&r[24], &r[25]), ("fail", "bp;temp"));
    assert_eq!((&r[26], &r[27], &r[28]), ("ng", "顔色", "管理 花子"));
    assert_eq!(&r[29], "ng");
    // 基準値との差 (業務前 二十三 ヌ)。判定の無い記録は空欄
    assert_eq!((&r[44], &r[45], &r[46]), ("0.6", "15", "-3"));
    assert_eq!((&rows[0][44], &rows[0][45], &rows[0][46]), ("", "", ""));
    assert_eq!((&r[35], &r[36], &r[38]), ("C1", "", "cert_no"));
    assert_eq!(
        (&r[39], &r[40], &r[41], &r[42], &r[43]),
        (
            "品川 100 あ 12-34",
            "carins",
            "再開 太郎",
            "体調不良",
            "別の乗務員に交代"
        )
    );
    // record_data に無い新しい欄は空欄
    assert_eq!(
        (
            &rows[0][39],
            &rows[0][40],
            &rows[0][41],
            &rows[0][42],
            &rows[0][43]
        ),
        ("", "", "", "", "")
    );

    // 絞り込みは一覧と同じ
    let one = call_with(
        &app,
        "GET",
        "/api/tenko/records/csv?date_from=2026-10-06T00:00:00Z",
        Some(t),
        &[],
        None,
    )
    .await;
    assert_eq!(String::from_utf8(one.body).unwrap().lines().count(), 2);
}

/// 測定 1 件 (血圧の時刻・医療の測定の時刻) を足して id を返す
async fn measurement(t: uuid::Uuid, e: uuid::Uuid, bp_at: &str, medical_at: &str) -> uuid::Uuid {
    admin()
        .await
        .query_one(
            &format!(
                "INSERT INTO alc_api.measurements (tenant_id, employee_id, status, systolic, diastolic, \
                 bp_measured_at, medical_measured_at) \
                 VALUES ($1, $2, 'completed', 120, 80, {bp_at}, {medical_at}) RETURNING id"
            ),
            &[&t, &e],
        )
        .await
        .unwrap()
        .get(0)
}

/// 血圧の測定時刻・測定元 (Refs ippoan/alc-app#676): 測定台で事前に測った血圧を写した点呼は「事前測定」、
/// 点呼のときに測った (bp_measured_at が NULL・医療の測定と同じ時刻) は「点呼時」、血圧の無い記録は空欄。
/// 別テナントの測定は引かない
#[tokio::test]
async fn csv_bp_source() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let e = employee(t, "血圧 一郎").await;
    let eo = employee(other, "他社 次郎").await;
    let prior = measurement(t, e, "'2026-11-01T21:00:00Z'", "'2026-11-01T23:30:00Z'").await;
    let at_tenko = measurement(t, e, "NULL", "'2026-11-02T23:30:00Z'").await;
    let same = measurement(t, e, "'2026-11-03T23:30:00Z'", "'2026-11-03T23:30:00Z'").await;
    let foreign = measurement(
        other,
        eo,
        "'2026-11-04T21:00:00Z'",
        "'2026-11-04T23:30:00Z'",
    )
    .await;
    let bp = [("systolic", "120"), ("diastolic", "80")];
    for (mid, at, with_bp) in [
        (Some(prior), "2026-11-01T23:31:00Z", true),
        (Some(at_tenko), "2026-11-02T23:31:00Z", true),
        (Some(same), "2026-11-03T23:31:00Z", true),
        // 別テナントの測定 id を持つ記録 (JOIN しない → 点呼時・医療の時刻も空)
        (Some(foreign), "2026-11-04T23:31:00Z", true),
        // 血圧なし (業務後点呼)
        (Some(prior), "2026-11-05T09:00:00Z", false),
        // 測定 id が UUID の形でない記録
        (None, "2026-11-06T09:00:00Z", true),
    ] {
        let s = session(t, e, "自動点呼", "completed", false, None).await;
        let data = match mid {
            Some(m) => format!("'{{\"measurement_id\": \"{m}\"}}'"),
            None => r#"'{"measurement_id": "x"}'"#.to_string(),
        };
        let mut extra: Vec<(&str, &str)> = vec![("record_data", data.as_str())];
        if with_bp {
            extra.extend(bp);
        } else {
            extra.push(("tenko_type", "'post_operation'"));
        }
        record(t, s, e, at, false, &extra).await;
    }

    let got = call(&app, "GET", "/api/tenko/records/csv", Some(t), None).await;
    assert_eq!(got.status, 200);
    let text = String::from_utf8(got.body[3..].to_vec()).unwrap();
    let mut rdr = csv::Reader::from_reader(text.as_bytes());
    let rows: Vec<(String, String)> = rdr
        .records()
        .map(|r| {
            let r = r.unwrap();
            (r[52].to_string(), r[53].to_string())
        })
        .collect();
    let p = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        rows,
        vec![
            p("", "点呼時"),
            p("", ""),
            p("", "点呼時"),
            p("2026-11-03T23:30:00+00:00", "点呼時"),
            p("2026-11-02T23:30:00+00:00", "点呼時"),
            p("2026-11-01T21:00:00+00:00", "事前測定"),
        ]
    );
}

/// 端末つきの測定 1 件を足して id を返す
async fn device_measurement(t: uuid::Uuid, e: uuid::Uuid, device: &str) -> uuid::Uuid {
    admin()
        .await
        .query_one(
            "INSERT INTO alc_api.measurements (tenant_id, employee_id, status, device_id) \
             VALUES ($1, $2, 'completed', $3) RETURNING id",
            &[&t, &e, &device],
        )
        .await
        .unwrap()
        .get(0)
}

/// 端末を営業所に所属させる
async fn office_device(t: uuid::Uuid, office: uuid::Uuid, device: &str) {
    admin()
        .await
        .execute(
            "INSERT INTO alc_api.tenko_office_devices (tenant_id, office_id, device_id) VALUES ($1, $2, $3)",
            &[&t, &office, &device],
        )
        .await
        .unwrap();
}

/// 区分・端末・営業所の絞り込み (画面の点呼の一覧と同じ。Refs ippoan/alc-app#676): 区分は記録の生の点呼方法、
/// 端末・営業所は記録の測定の端末で見る。測定の無い記録は端末・営業所を選ぶと出ない。別テナントの営業所は効かない。
/// 一覧と CSV の両方
#[tokio::test]
async fn list_and_csv_filter_by_method_device_office() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let e = employee(t, "絞込 一郎").await;
    let office_a = support::office(t, "営業所A", None).await;
    let office_b = support::office(t, "営業所B", None).await;
    let office_other = support::office(other, "他社の営業所", None).await;
    office_device(t, office_a, "dev-a").await;
    office_device(t, office_b, "dev-b").await;
    // 別テナントの営業所に同じ名前の端末 (効かない)
    office_device(other, office_other, "dev-a").await;
    let ma = device_measurement(t, e, "dev-a").await;
    let mb = device_measurement(t, e, "dev-b").await;

    let add = |mid: Option<uuid::Uuid>, method: &'static str, at: &'static str| {
        let data = match mid {
            Some(m) => format!("'{{\"measurement_id\": \"{m}\"}}'"),
            None => "'{}'".to_string(),
        };
        async move {
            let s = session(t, e, method, "completed", false, None).await;
            let m = format!("'{method}'");
            record(
                t,
                s,
                e,
                at,
                false,
                &[("record_data", data.as_str()), ("tenko_method", m.as_str())],
            )
            .await
        }
    };
    let ra = add(Some(ma), "自動点呼", "2026-12-01T09:00:00Z").await;
    let rb = add(Some(mb), "IT点呼", "2026-12-02T09:00:00Z").await;
    let rn = add(None, "自動点呼", "2026-12-03T09:00:00Z").await;

    let ids = |q: String| {
        let app = &app;
        async move {
            let v = call(app, "GET", &format!("/api/tenko/records{q}"), Some(t), None)
                .await
                .json();
            assert_eq!(
                v["total"],
                json!(v["records"].as_array().unwrap().len()),
                "{q}"
            );
            v["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect::<Vec<_>>()
        }
    };
    let csv_rows = |q: String| {
        let app = &app;
        async move {
            let got = call(
                app,
                "GET",
                &format!("/api/tenko/records/csv{q}"),
                Some(t),
                None,
            )
            .await;
            assert_eq!(got.status, 200, "{q}");
            String::from_utf8(got.body[3..].to_vec())
                .unwrap()
                .lines()
                .count()
                - 1
        }
    };

    // 指定なしは今までどおり全件
    assert_eq!(
        ids(String::new()).await,
        vec![json!(rn), json!(rb), json!(ra)]
    );
    assert_eq!(csv_rows(String::new()).await, 3);
    // 区分
    let q = "?tenko_method=自動点呼".to_string();
    assert_eq!(ids(q.clone()).await, vec![json!(rn), json!(ra)]);
    assert_eq!(csv_rows(q).await, 2);
    assert_eq!(ids("?tenko_method=IT点呼".into()).await, vec![json!(rb)]);
    // 端末 (測定の無い記録は出ない)
    let q = "?device_id=dev-b".to_string();
    assert_eq!(ids(q.clone()).await, vec![json!(rb)]);
    assert_eq!(csv_rows(q).await, 1);
    assert!(ids("?device_id=dev-x".into()).await.is_empty());
    // 営業所
    let q = format!("?office_id={office_a}");
    assert_eq!(ids(q.clone()).await, vec![json!(ra)]);
    assert_eq!(csv_rows(q).await, 1);
    // 別テナントの営業所 (同じ名前の端末を持つ) は効かない
    let q = format!("?office_id={office_other}");
    assert!(ids(q.clone()).await.is_empty());
    assert_eq!(csv_rows(q).await, 0);
    // 組み合わせ
    assert!(ids(format!("?office_id={office_a}&tenko_method=IT点呼"))
        .await
        .is_empty());
    assert!(ids(format!("?office_id={office_a}&device_id=dev-b"))
        .await
        .is_empty());
    // 不正な営業所は 400 (axum の Query)
    assert_eq!(
        call(&app, "GET", "/api/tenko/records?office_id=x", Some(t), None)
            .await
            .status,
        400
    );
}

/// 期間は点呼の開始 (セッションの started_at) で比べる (画面の点呼の一覧と同じ基準。Refs ippoan/alc-app#676)。
/// セッションが引けない (別テナント)・開始が NULL の記録は記録の時刻で比べる。並び順は記録の時刻のまま。一覧と CSV の両方
#[tokio::test]
async fn period_filters_by_session_start() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let e = employee(t, "期間 一郎").await;
    let eo = employee(other, "他社 三郎").await;
    let started = |s: uuid::Uuid, at: &'static str| async move {
        admin()
            .await
            .execute(
                &format!("UPDATE alc_api.tenko_sessions SET started_at = '{at}' WHERE id = $1"),
                &[&s],
            )
            .await
            .unwrap();
    };
    // 開始は期間内 (12-10)・記録は期間外 (12-11 の未明)
    let s1 = session(t, e, "自動点呼", "completed", false, None).await;
    started(s1, "2026-12-10T23:00:00Z").await;
    let r_in = record(t, s1, e, "2026-12-11T01:00:00Z", false, &[]).await;
    // 開始は期間外 (12-09)・記録は期間内
    let s2 = session(t, e, "自動点呼", "completed", false, None).await;
    started(s2, "2026-12-09T23:00:00Z").await;
    record(t, s2, e, "2026-12-10T01:00:00Z", false, &[]).await;
    // 開始が NULL のセッション → 記録の時刻 (期間内)
    let s3 = session(t, e, "自動点呼", "completed", false, None).await;
    let r_null = record(t, s3, e, "2026-12-10T12:00:00Z", false, &[]).await;
    // 別テナントのセッションを指す記録 (開始は期間外) → 記録の時刻 (期間内)
    let so = session(other, eo, "自動点呼", "completed", false, None).await;
    started(so, "2026-12-01T00:00:00Z").await;
    let r_foreign = record(t, so, e, "2026-12-10T13:00:00Z", false, &[]).await;

    let q = "?date_from=2026-12-10T00:00:00Z&date_to=2026-12-10T23:59:59Z";
    let v = call(
        &app,
        "GET",
        &format!("/api/tenko/records{q}"),
        Some(t),
        None,
    )
    .await
    .json();
    let ids: Vec<_> = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    // 並びは記録の時刻の新しい順
    assert_eq!(ids, vec![json!(r_in), json!(r_foreign), json!(r_null)]);
    assert_eq!(v["total"], json!(3));
    let got = call(
        &app,
        "GET",
        &format!("/api/tenko/records/csv{q}"),
        Some(t),
        None,
    )
    .await;
    assert_eq!(got.status, 200);
    let text = String::from_utf8(got.body[3..].to_vec()).unwrap();
    let mut rdr = csv::Reader::from_reader(text.as_bytes());
    let csv_ids: Vec<String> = rdr.records().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(
        csv_ids,
        vec![r_in.to_string(), r_foreign.to_string(), r_null.to_string()]
    );
}
