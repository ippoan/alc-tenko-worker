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
    // 指示事項のある記録だけ (無い・空白だけは除く。false と省略は絞らない)
    assert!(ids("?with_instruction=true").await.is_empty());
    assert_eq!(ids("?with_instruction=false").await.len(), 2);
    let ot = tenant().await;
    let oe = employee(ot, "指示 太郎").await;
    let mut made = Vec::new();
    for text in ["'雪道に注意'", "'  '", "NULL"] {
        let s = session(ot, oe, "遠隔点呼", "completed", false, None).await;
        made.push(
            record(
                ot,
                s,
                oe,
                "2026-10-01T09:00:00Z",
                false,
                &[("instruction", text)],
            )
            .await,
        );
    }
    let got = call(
        &app,
        "GET",
        "/api/tenko/records?with_instruction=true",
        Some(ot),
        None,
    )
    .await
    .json();
    assert_eq!(
        (&got["total"], &got["records"][0]["id"]),
        (&json!(1), &json!(made[0]))
    );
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
    assert_eq!(rdr.headers().unwrap().len(), 62);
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
            "bp_source",
            "identity_has_face_photo",
            "identity_has_clip",
            "blow_has_video",
            "parent_record_id",
            "interrupt_close_reason",
            "interrupt_closed_by_name",
            "interrupt_closed_at",
            "vehicle_number_typed"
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
            "2026-10-04T19:00:00+09:00",
            "2026-10-04T20:00:00+09:00"
        )
    );
    // 判定の表に行が無い記録は空欄 (220 より前の判定・判定なし)
    assert_eq!((&rows[1][47], &rows[1][50], &rows[1][51]), ("", "", ""));
    // 新しい順。自動点呼は判定なし
    assert_eq!(&rows[0][3], "自動点呼");
    assert_eq!(&rows[0][26], "");
    let r = &rows[1];
    assert_eq!(&r[3], "対面点呼");
    // 時刻は日本時間 (+09:00)
    assert_eq!(&r[7], "2026-10-05T18:01:00+09:00");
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
            p("2026-11-04T08:30:00+09:00", "点呼時"),
            p("2026-11-03T08:30:00+09:00", "点呼時"),
            p("2026-11-02T06:00:00+09:00", "事前測定"),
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
/// 開始が NULL のセッションの記録は記録の時刻で比べる。並び順は記録の時刻のまま。一覧と CSV の両方
#[tokio::test]
async fn period_filters_by_session_start() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "期間 一郎").await;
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
    assert_eq!(ids, vec![json!(r_in), json!(r_null)]);
    assert_eq!(v["total"], json!(2));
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
    assert_eq!(csv_ids, vec![r_in.to_string(), r_null.to_string()]);
}

/// CSV の本文を BOM を剥いで読む (先頭の BOM も確かめる)
async fn csv_body(
    app: &support::App,
    t: uuid::Uuid,
    q: &str,
) -> (Vec<String>, Vec<csv::StringRecord>) {
    let got = call(
        app,
        "GET",
        &format!("/api/tenko/records/csv{q}"),
        Some(t),
        None,
    )
    .await;
    assert_eq!(got.status, 200, "{q}");
    assert_eq!(&got.body[..3], &[0xEF, 0xBB, 0xBF], "{q}");
    let text = String::from_utf8(got.body[3..].to_vec()).unwrap();
    let mut rdr = csv::Reader::from_reader(text.as_bytes());
    let headers = rdr.headers().unwrap().iter().map(str::to_string).collect();
    (headers, rdr.records().map(|r| r.unwrap()).collect())
}

/// 本人確認の顔写真・監視カメラの切り出し・吹きかけの録画の有無 (Refs ippoan/alc-app#676 のト・チ)。
/// 写真は本人確認の行の face_photo_url、切り出しは本人確認に結ばれた取れた (ready) 切り出しだけ、録画は記録の測定の video_url
#[tokio::test]
async fn csv_media_flags() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "映像 一郎").await;
    let adm = admin().await;
    let camera: uuid::Uuid = adm
        .query_one(
            "INSERT INTO alc_api.cameras (tenant_id, name) VALUES ($1, 'カメラ1') RETURNING id",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    // 本人確認 1 件 (写真の有無) と、その切り出し (status) を足す
    let identity = |s: uuid::Uuid,
                    photo: Option<&'static str>,
                    clip: Option<&'static str>,
                    at: &'static str| {
        let adm = &adm;
        async move {
            let ev: uuid::Uuid = adm
                .query_one(
                    "INSERT INTO alc_api.tenko_identity_events (tenant_id, session_id, employee_id, phase, face_photo_url, occurred_at) \
                     VALUES ($1, $2, $3, 'start', $4, $5::text::timestamptz) RETURNING id",
                    &[&t, &s, &e, &photo, &at],
                )
                .await
                .unwrap()
                .get(0);
            if let Some(status) = clip {
                let c: uuid::Uuid = adm
                    .query_one(
                        "INSERT INTO alc_api.cam_clips (tenant_id, camera_id, started_at, ended_at, r2_key, status) \
                         VALUES ($1, $2, $3::text::timestamptz, $3::text::timestamptz + interval '20 seconds', 'k', $4) RETURNING id",
                        &[&t, &camera, &at, &status],
                    )
                    .await
                    .unwrap()
                    .get(0);
                adm.execute(
                    "INSERT INTO alc_api.cam_clip_events (tenant_id, camera_id, clip_id, source_table, source_id, kind, occurred_at) \
                     VALUES ($1, $2, $3, 'tenko_identity_events', $4, 'tenko_identity', $5::text::timestamptz)",
                    &[&t, &camera, &c, &ev, &at],
                )
                .await
                .unwrap();
            }
        }
    };
    let video = |v: Option<&'static str>| {
        let adm = &adm;
        async move {
            let m: uuid::Uuid = adm
                .query_one(
                    "INSERT INTO alc_api.measurements (tenant_id, employee_id, status, video_url) \
                     VALUES ($1, $2, 'completed', $3) RETURNING id",
                    &[&t, &e, &v],
                )
                .await
                .unwrap()
                .get(0);
            format!("'{{\"measurement_id\": \"{m}\"}}'")
        }
    };
    // 全部あり: 写真の本人確認 + 写真なしの本人確認の取れた切り出し + 録画
    let s1 = session(t, e, "自動点呼", "completed", false, None).await;
    identity(
        s1,
        Some("r2://alc-media/x.jpg"),
        None,
        "2026-12-01T09:00:00Z",
    )
    .await;
    identity(s1, None, Some("ready"), "2026-12-01T09:05:00Z").await;
    let d1 = video(Some("r2://alc-media/v.webm")).await;
    record(
        t,
        s1,
        e,
        "2026-12-01T09:10:00Z",
        false,
        &[("record_data", d1.as_str())],
    )
    .await;
    // 全部なし: 写真なし・切り出しは失敗だけ・測定に録画なし
    let s2 = session(t, e, "自動点呼", "completed", false, None).await;
    identity(s2, None, Some("failed"), "2026-12-02T09:00:00Z").await;
    let d2 = video(None).await;
    record(
        t,
        s2,
        e,
        "2026-12-02T09:10:00Z",
        false,
        &[("record_data", d2.as_str())],
    )
    .await;
    // 本人確認も測定も無い記録
    let s3 = session(t, e, "自動点呼", "completed", false, None).await;
    record(t, s3, e, "2026-12-03T09:10:00Z", false, &[]).await;

    let flags = |rows: &[csv::StringRecord]| {
        rows.iter()
            .map(|r| (r[54].to_string(), r[55].to_string(), r[56].to_string()))
            .collect::<Vec<_>>()
    };
    let f = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    let (_, rows) = csv_body(&app, t, "").await;
    assert_eq!(
        flags(&rows),
        vec![
            f("false", "false", "false"),
            f("false", "false", "false"),
            f("true", "true", "true"),
        ]
    );
    let (_, rows) = csv_body(&app, t, "?format=ja").await;
    assert_eq!(
        flags(&rows),
        vec![
            f("なし", "なし", "なし"),
            f("なし", "なし", "なし"),
            f("あり", "あり", "あり")
        ]
    );
    // 一覧の JSON には出さない
    let v = call(&app, "GET", "/api/tenko/records", Some(t), None)
        .await
        .json();
    assert!(v["records"][0].get("identity_has_face_photo").is_none());
}

/// 親の点呼の記録 ID (最後の列): 中断を再開した子の点呼 (セッションの `parent_session_id`) の行に、親のセッションの
/// 最新の記録の ID。親の無い点呼・記録の無い親は空欄。一覧の JSON には出さない
#[tokio::test]
async fn csv_parent_record_id() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "再開 次郎").await;
    let adm = admin().await;
    let parent = session(t, e, "自動点呼", "interrupted", false, None).await;
    record(t, parent, e, "2026-12-01T09:00:00Z", false, &[]).await;
    let parent_latest = record(t, parent, e, "2026-12-01T09:05:00Z", false, &[]).await;
    let child = session(t, e, "自動点呼", "completed", false, None).await;
    // 記録の無い親を持つ子
    let empty_parent = session(t, e, "自動点呼", "interrupted", false, None).await;
    let orphan = session(t, e, "自動点呼", "completed", false, None).await;
    for (c, p) in [(child, parent), (orphan, empty_parent)] {
        adm.execute(
            "UPDATE alc_api.tenko_sessions SET parent_session_id = $2 WHERE id = $1",
            &[&c, &p],
        )
        .await
        .unwrap();
    }
    let child_record = record(t, child, e, "2026-12-01T10:00:00Z", false, &[]).await;
    let orphan_record = record(t, orphan, e, "2026-12-02T10:00:00Z", false, &[]).await;

    for q in ["", "?format=ja"] {
        let (h, rows) = csv_body(&app, t, q).await;
        assert_eq!(h.len(), 62, "{q}");
        let got = rows
            .iter()
            .map(|r| (r[0].to_string(), r[57].to_string()))
            .collect::<Vec<_>>();
        assert!(
            got.contains(&(child_record.to_string(), parent_latest.to_string())),
            "{q} {got:?}"
        );
        assert!(
            got.contains(&(orphan_record.to_string(), String::new())),
            "{q}"
        );
        // 親の記録自身は親を持たない
        assert!(
            got.contains(&(parent_latest.to_string(), String::new())),
            "{q}"
        );
        assert_eq!(got.len(), 4, "{q}");
    }
    let v = call(&app, "GET", "/api/tenko/records", Some(t), None)
        .await
        .json();
    assert!(v["records"][0].get("parent_record_id").is_none());
}

/// `?format=ja`: 見出し・値を日本語に (時刻の形は既定と同じ日本時間の RFC 3339。BOM 付き)。ほかの値は既定の形式。
/// 既定の形式の時刻も日本時間 (+09:00) で、UTC の形が残らない
#[tokio::test]
async fn csv_format_ja() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "日本 一郎").await;
    let s1 = session(t, e, "自動点呼", "cancelled", false, None).await;
    record(
        t,
        s1,
        e,
        "2026-12-01T15:30:00Z",
        false,
        &[
            ("status", "'cancelled'"),
            ("alcohol_result", "'pass'"),
            ("alcohol_value", "0.1"),
            ("report_no_report", "false"),
            ("self_declaration", r#"'{"illness": true, "fatigue": false, "sleep_deprivation": false}'"#),
            ("safety_judgment", r#"'{"status": "fail", "failed_items": ["illness", "temp"]}'"#),
            ("daily_inspection", r#"'{"tires": "ng"}'"#),
            (
                "record_data",
                r#"'{"cancel_reason": "アルコール検知", "vehicle_number_source": "carins", "carins_matched_by": "cert_no", "carins_expires_on": "2027-03-31"}'"#,
            ),
        ],
    )
    .await;
    let s2 = session(t, e, "自動点呼", "cancelled", false, None).await;
    record(
        t,
        s2,
        e,
        "2026-12-02T09:00:00Z",
        false,
        &[
            ("tenko_type", "'post_operation'"),
            ("status", "'cancelled'"),
            ("record_data", r#"'{"cancel_reason": "体調不良"}'"#),
        ],
    )
    .await;
    let s3 = session(t, e, "自動点呼", "completed", false, None).await;
    record(
        t,
        s3,
        e,
        "2026-12-03T09:00:00Z",
        false,
        &[("alcohol_result", "'normal'"), ("alcohol_value", "0")],
    )
    .await;

    let (h, rows) = csv_body(&app, t, "?format=ja").await;
    assert_eq!(h.len(), 62);
    assert_eq!(h[0], "記録ID");
    assert_eq!(
        h[3],
        "区分 (業務前 要件20・23 のホ / 業務後 要件11・14 のホ)"
    );
    assert_eq!(h[16], "指示事項 (業務前 要件20・23 のカ)");
    assert_eq!(
        h[56],
        "吹きかけの録画 (業務前 要件20・23 のチ / 業務後 要件11・14 のチ)"
    );
    assert_eq!(h[57], "親の点呼の記録ID");
    let (r3, r2, r1) = (&rows[0], &rows[1], &rows[2]);
    // 種別・状態 (中止 / 取消 / 完了)
    assert_eq!((&r1[2], &r1[4]), ("業務前", "中止"));
    assert_eq!((&r2[2], &r2[4]), ("業務後", "取消"));
    assert_eq!(&r3[4], "完了");
    // アルコール (値が 0 より上の pass は検知)・真偽値
    assert_eq!((&r1[9], &r3[9]), ("検知", "正常"));
    assert_eq!(&r1[11], "なし");
    assert_eq!(
        (&r1[20], &r1[21], &r1[22], &r1[23]),
        ("なし", "あり", "なし", "なし")
    );
    // 安全判定・不合格項目・日常点検・車番の取得元・照合方法。日付だけの列はそのまま
    assert_eq!((&r1[24], &r1[25], &r1[29]), ("不合格", "疾病;temp", "NG"));
    assert_eq!(
        (&r1[40], &r1[38], &r1[37]),
        ("車検証", "管理番号", "2027-03-31")
    );
    // 時刻は日本時間 (日付をまたぐ)
    assert_eq!(&r1[33], "2026-12-02T00:30:00+09:00");
    // 空は空のまま
    assert_eq!((&r2[9], &r2[20], &r2[21]), ("", "", ""));

    // 既定の形式 (format の値が ja 以外も) は英語のまま。時刻は日本時間
    for q in ["", "?format=en"] {
        let (h, rows) = csv_body(&app, t, q).await;
        assert_eq!(
            (h[0].as_str(), h[3].as_str()),
            ("record_id", "tenko_method")
        );
        let r1 = &rows[2];
        assert_eq!(
            (&r1[2], &r1[4], &r1[9], &r1[21]),
            ("pre_operation", "cancelled", "pass", "true")
        );
        assert_eq!(&r1[33], "2026-12-02T00:30:00+09:00");
        for r in &rows {
            assert!(
                !r.iter().any(|c| c.ends_with('Z') || c.ends_with("+00:00")),
                "{r:?}"
            );
        }
    }
}

/// 「中断で終了」の 3 列 (理由・終了した運行管理者・時刻。業務前 二十・二十三 のタ): record_data から読み、時刻は日本時間。
/// 無い記録は空欄。`?format=ja` の状態は「中断で終了」(時刻が読めないものは元の状態のまま)。
/// 末尾の「乗務員が入力した車両番号」(record_data の `vehicle_number_typed`) もここで見る (無い記録は空欄)
#[tokio::test]
async fn csv_interrupt_close() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "中断 三郎").await;
    let closed = session(t, e, "自動点呼", "interrupted", false, None).await;
    record(
        t,
        closed,
        e,
        "2026-12-10T09:00:00Z",
        false,
        &[
            ("status", "'interrupted'"),
            (
                "record_data",
                r#"'{"interrupt_close_reason": "血圧が平時の値から外れた", "interrupt_closed_by_name": "管理 花子", "interrupt_closed_at": "2026-12-10T15:30:00.250Z", "alternative_measure": "別の乗務員に交替", "vehicle_number_typed": "3728"}'"#,
            ),
        ],
    )
    .await;
    let broken = session(t, e, "自動点呼", "interrupted", false, None).await;
    record(
        t,
        broken,
        e,
        "2026-12-11T09:00:00Z",
        false,
        &[
            ("status", "'interrupted'"),
            ("record_data", r#"'{"interrupt_closed_at": "不明"}'"#),
        ],
    )
    .await;
    let plain = session(t, e, "自動点呼", "completed", false, None).await;
    record(t, plain, e, "2026-12-12T09:00:00Z", false, &[]).await;

    let (h, rows) = csv_body(&app, t, "").await;
    assert_eq!(
        (h[58].as_str(), h[59].as_str(), h[60].as_str()),
        (
            "interrupt_close_reason",
            "interrupt_closed_by_name",
            "interrupt_closed_at"
        )
    );
    let (r_plain, r_broken, r_closed) = (&rows[0], &rows[1], &rows[2]);
    assert_eq!(
        (&r_closed[58], &r_closed[59], &r_closed[60]),
        (
            "血圧が平時の値から外れた",
            "管理 花子",
            "2026-12-11T00:30:00.250+09:00"
        )
    );
    assert_eq!(&r_closed[43], "別の乗務員に交替");
    assert_eq!(&r_closed[4], "interrupted");
    assert_eq!((&r_broken[58], &r_broken[60]), ("", ""));
    assert_eq!((&r_plain[58], &r_plain[59], &r_plain[60]), ("", "", ""));
    // 乗務員が打った車両番号 (末尾の列)。key が無い記録は空
    assert_eq!(h[61].as_str(), "vehicle_number_typed");
    assert_eq!((&r_closed[61], &r_plain[61]), ("3728", ""));

    let (h, rows) = csv_body(&app, t, "?format=ja").await;
    assert_eq!(
        (h[58].as_str(), h[59].as_str(), h[60].as_str()),
        (
            "中断で終了の理由 (業務前 要件20・23 のタ)",
            "中断で終了した運行管理者 (業務前 要件20・23 のタ)",
            "中断で終了した時刻 (業務前 要件20・23 のタ)"
        )
    );
    assert_eq!(
        (&rows[2][4], &rows[1][4], &rows[0][4]),
        ("中断で終了", "中断", "完了")
    );
    assert_eq!(&rows[2][60], "2026-12-11T00:30:00.250+09:00");
    assert_eq!(h[61].as_str(), "乗務員が入力した車両番号");
    assert_eq!((&rows[2][61], &rows[0][61]), ("3728", ""));
}
