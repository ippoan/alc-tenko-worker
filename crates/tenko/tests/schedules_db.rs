//! 点呼の予定とダッシュボードを実 DB で通す (rust-alc-api の tenko_schedules・dashboard の要点)。

mod support;

use serde_json::{json, Value};
use support::{admin, app, call, call_dev, call_with, employee, session, tenant};
use uuid::Uuid;

fn body(employee: Uuid, tenko_type: &str, at: &str, instruction: Option<&str>) -> Value {
    json!({
        "employee_id": employee,
        "tenko_type": tenko_type,
        "responsible_manager_name": "管理 一郎",
        "scheduled_at": at,
        "instruction": instruction,
    })
}

#[tokio::test]
async fn schedule_crud() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;
    let e = employee(t, "予定 太郎").await;

    // 検査: 種類・業務前の指示事項
    for bad in [
        body(e, "other", "2026-10-28T00:00:00Z", Some("x")),
        body(e, "pre_operation", "2026-10-28T00:00:00Z", None),
    ] {
        assert_eq!(
            call(&app, "POST", "/api/tenko/schedules", Some(t), Some(bad))
                .await
                .status,
            400
        );
    }

    let mut with_vehicle = body(
        e,
        "pre_operation",
        "2026-10-28T00:00:00Z",
        Some("飲酒に注意"),
    );
    with_vehicle["vehicle_number"] = json!("品川 100 あ 12-34");
    let got = call(
        &app,
        "POST",
        "/api/tenko/schedules",
        Some(t),
        Some(with_vehicle),
    )
    .await;
    assert_eq!(got.status, 201);
    let a = got.json();
    assert_eq!(a["consumed"], false);
    assert_eq!(a["vehicle_number"], "品川 100 あ 12-34");
    assert_eq!(a["instruction"], "飲酒に注意");
    assert_eq!(a["overdue_notified_at"], json!(null));
    let a_id = a["id"].as_str().unwrap().to_owned();

    // 一括 (空は 400、1 件でも検査に外れたら 400)
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/tenko/schedules/batch",
            Some(t),
            Some(json!({ "schedules": [] }))
        )
        .await
        .status,
        400
    );
    let mixed = json!({ "schedules": [body(e, "post_operation", "2026-10-29T00:00:00Z", None), body(e, "x", "2026-10-29T00:00:00Z", None)] });
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/tenko/schedules/batch",
            Some(t),
            Some(mixed)
        )
        .await
        .status,
        400
    );
    let batch = json!({ "schedules": [body(e, "post_operation", "2026-10-29T00:00:00Z", None), body(e, "post_operation", "2026-10-30T00:00:00Z", None)] });
    let got = call(
        &app,
        "POST",
        "/api/tenko/schedules/batch",
        Some(t),
        Some(batch),
    )
    .await;
    assert_eq!(got.status, 201);
    assert_eq!(got.json().as_array().unwrap().len(), 2);
    // 省略した車両番号は null (一括にも車両番号を渡せる)
    assert_eq!(got.json()[0]["vehicle_number"], json!(null));
    let mut v = body(e, "post_operation", "2026-10-29T12:00:00Z", None);
    v["vehicle_number"] = json!("札幌 300 い 56-78");
    let vb = call(
        &app,
        "POST",
        "/api/tenko/schedules/batch",
        Some(t),
        Some(json!({ "schedules": [v] })),
    )
    .await;
    assert_eq!(vb.status, 201);
    assert_eq!(vb.json()[0]["vehicle_number"], "札幌 300 い 56-78");
    let vb_id = vb.json()[0]["id"].as_str().unwrap().to_owned();
    // 更新: 渡せば変わり、渡さなければ (null) そのまま
    let up = call(
        &app,
        "PUT",
        &format!("/api/tenko/schedules/{vb_id}"),
        Some(t),
        Some(json!({ "vehicle_number": "旭川 100 う 11-11" })),
    )
    .await;
    assert_eq!(up.json()["vehicle_number"], "旭川 100 う 11-11");
    let keep = call(
        &app,
        "PUT",
        &format!("/api/tenko/schedules/{vb_id}"),
        Some(t),
        Some(json!({ "instruction": "x" })),
    )
    .await;
    assert_eq!(keep.json()["vehicle_number"], "旭川 100 う 11-11");
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/tenko/schedules/{vb_id}"),
            Some(t),
            None
        )
        .await
        .status,
        204
    );

    // 一覧 (予定の新しい順)・絞り込み・頁
    let list = call(&app, "GET", "/api/tenko/schedules", Some(t), None)
        .await
        .json();
    assert_eq!(list["total"], 3);
    assert_eq!(list["schedules"][2]["id"], json!(a_id));
    let pre = call(
        &app,
        "GET",
        "/api/tenko/schedules?tenko_type=pre_operation&consumed=false",
        Some(t),
        None,
    )
    .await
    .json();
    assert_eq!(pre["total"], 1);
    let ranged = call(&app, "GET", &format!("/api/tenko/schedules?employee_id={e}&date_from=2026-10-29T00:00:00Z&date_to=2026-10-29T23:00:00Z&page=1&per_page=10"), Some(t), None).await.json();
    assert_eq!(
        (ranged["total"].clone(), ranged["per_page"].clone()),
        (json!(1), json!(10))
    );
    assert_eq!(
        call(&app, "GET", "/api/tenko/schedules", Some(other), None)
            .await
            .json()["total"],
        0
    );

    // 1 件・更新・未消費の予定
    let one = call(
        &app,
        "GET",
        &format!("/api/tenko/schedules/{a_id}"),
        Some(t),
        None,
    )
    .await;
    assert_eq!((one.status, one.json()["id"].clone()), (200, json!(a_id)));
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/tenko/schedules/{a_id}"),
            Some(other),
            None
        )
        .await
        .status,
        404
    );
    let upd = call(
        &app,
        "PUT",
        &format!("/api/tenko/schedules/{a_id}"),
        Some(t),
        Some(json!({ "instruction": "睡眠に注意" })),
    )
    .await;
    assert_eq!(upd.status, 200);
    assert_eq!(
        (
            upd.json()["instruction"].clone(),
            upd.json()["responsible_manager_name"].clone()
        ),
        (json!("睡眠に注意"), json!("管理 一郎"))
    );
    let pending = call(
        &app,
        "GET",
        &format!("/api/tenko/schedules/pending/{e}"),
        Some(t),
        None,
    )
    .await
    .json();
    assert_eq!(pending.as_array().unwrap().len(), 3);
    assert_eq!(pending[0]["id"], json!(a_id));

    // 消費済みは更新も削除もしない
    admin()
        .await
        .execute(
            "UPDATE alc_api.tenko_schedules SET consumed = TRUE WHERE id = $1",
            &[&Uuid::parse_str(&a_id).unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/api/tenko/schedules/{a_id}"),
            Some(t),
            Some(json!({}))
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/tenko/schedules/{a_id}"),
            Some(t),
            None
        )
        .await
        .status,
        404
    );
    let b_id = list["schedules"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/tenko/schedules/{b_id}"),
            Some(t),
            None
        )
        .await
        .status,
        204
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/tenko/schedules/{b_id}"),
            Some(t),
            None
        )
        .await
        .status,
        404
    );

    // dev の軸: dev で作った予定は dev でしか見えない
    let dev = call_with(
        &app,
        "POST",
        "/api/tenko/schedules",
        Some(t),
        &[("X-Device-Dev", "1")],
        Some(body(e, "post_operation", "2026-10-31T00:00:00Z", None)),
    )
    .await;
    assert_eq!(dev.status, 201);
    assert_eq!(
        call_dev(&app, "GET", "/api/tenko/schedules", t)
            .await
            .json()["total"],
        1
    );
    assert_eq!(
        call(&app, "GET", "/api/tenko/schedules", Some(t), None)
            .await
            .json()["total"],
        2
    );
}

#[tokio::test]
async fn dashboard_counts() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "画面 太郎").await;
    // 未消費の予定 2 件 (1 件は 2 時間前 = 超過)、消費済み 1 件
    let su = admin().await;
    for (at, consumed) in [
        ("now() - interval '2 hours'", false),
        ("now() + interval '1 hour'", false),
        ("now() - interval '3 hours'", true),
    ] {
        su.execute(
            &format!("INSERT INTO alc_api.tenko_schedules (tenant_id, employee_id, tenko_type, responsible_manager_name, scheduled_at, consumed) VALUES ($1, $2, 'post_operation', 'm', {at}, {consumed})"),
            &[&t, &e],
        )
        .await
        .unwrap();
    }
    for status in ["identity_verified", "interrupted", "completed", "cancelled"] {
        let s = session(t, e, "自動点呼", status, false, None).await;
        su.execute("UPDATE alc_api.tenko_sessions SET completed_at = now() WHERE id = $1 AND status IN ('completed', 'cancelled')", &[&s]).await.unwrap();
    }
    // 「中断で終了」した中断 (今日 1 件・昨日 1 件) は中断中に数えない。今日の分だけ interrupt_closed_today
    for at in ["now()", "now() - interval '1 day'"] {
        let s = session(t, e, "自動点呼", "interrupted", false, None).await;
        su.execute(
            &format!("UPDATE alc_api.tenko_sessions SET interrupt_closed_at = {at} WHERE id = $1"),
            &[&s],
        )
        .await
        .unwrap();
    }
    let got = call(&app, "GET", "/api/tenko/dashboard", Some(t), None).await;
    assert_eq!(got.status, 200);
    let v = got.json();
    assert_eq!(
        (
            v["pending_schedules"].clone(),
            v["active_sessions"].clone(),
            v["interrupted_sessions"].clone(),
            v["completed_today"].clone(),
            v["cancelled_today"].clone(),
            v["interrupt_closed_today"].clone()
        ),
        (json!(2), json!(1), json!(1), json!(1), json!(1), json!(1))
    );
    assert_eq!(v["overdue_schedules"].as_array().unwrap().len(), 1);
    // dev の軸は空
    let dev = call_dev(&app, "GET", "/api/tenko/dashboard", t)
        .await
        .json();
    assert_eq!(
        (
            dev["pending_schedules"].clone(),
            dev["active_sessions"].clone()
        ),
        (json!(0), json!(0))
    );
}

/// 点呼の設定: 行が無ければ 60 分、PUT で upsert、1〜1440 の外・読めない本文は 400、テナントごとに別
#[tokio::test]
async fn settings_get_put() {
    let app = app().await;
    let t = tenant().await;
    let other = tenant().await;

    let got = call(&app, "GET", "/api/tenko/settings", Some(t), None).await;
    assert_eq!(
        (got.status, got.json()),
        (
            200,
            json!({ "overdue_minutes": 60, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
        )
    );

    for bad in [0, -5, 1441] {
        let r = call(
            &app,
            "PUT",
            "/api/tenko/settings",
            Some(t),
            Some(json!({ "overdue_minutes": bad })),
        )
        .await;
        assert_eq!(
            (r.status, r.json()["error"].clone()),
            (400, json!("invalid_overdue_minutes")),
            "{bad}"
        );
    }
    for bad in [json!({}), json!({ "overdue_minutes": "30" }), json!([])] {
        let r = call(&app, "PUT", "/api/tenko/settings", Some(t), Some(bad)).await;
        assert_eq!(
            (r.status, r.json()["error"].clone()),
            (400, json!("invalid_body"))
        );
    }
    // 外れた値は保存されない
    assert_eq!(
        call(&app, "GET", "/api/tenko/settings", Some(t), None)
            .await
            .json(),
        json!({ "overdue_minutes": 60, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
    );

    // 境界ちょうどは通り、upsert (行が在っても置き換わる)
    for m in [1, 1440, 90] {
        let r = call(
            &app,
            "PUT",
            "/api/tenko/settings",
            Some(t),
            Some(json!({ "overdue_minutes": m })),
        )
        .await;
        assert_eq!(
            (r.status, r.json()),
            (
                200,
                json!({ "overdue_minutes": m, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
            )
        );
    }
    assert_eq!(
        call(&app, "GET", "/api/tenko/settings", Some(t), None)
            .await
            .json(),
        json!({ "overdue_minutes": 90, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
    );

    // 企業オプション「自動で遠隔点呼へ」: 送れば変わり、省略すれば今の値のまま (分数だけ送る画面を壊さない)
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(t),
        Some(json!({ "overdue_minutes": 90, "vitals_auto_remote": true })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (
            200,
            json!({ "overdue_minutes": 90, "vitals_auto_remote": true, "vitals_out_of_range_action": "auto_remote", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
        )
    );
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(t),
        Some(json!({ "overdue_minutes": 45 })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (
            200,
            json!({ "overdue_minutes": 45, "vitals_auto_remote": true, "vitals_out_of_range_action": "auto_remote", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
        )
    );
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(t),
        Some(json!({ "overdue_minutes": 45, "vitals_auto_remote": "yes" })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("invalid_body"))
    );
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(t),
        Some(json!({ "overdue_minutes": 90, "vitals_auto_remote": false })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (
            200,
            json!({ "overdue_minutes": 90, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
        )
    );
    let rows: i64 = admin()
        .await
        .query_one(
            "SELECT COUNT(*) FROM alc_api.tenko_settings WHERE tenant_id = $1",
            &[&t],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
    // ほかのテナントは既定のまま
    assert_eq!(
        call(&app, "GET", "/api/tenko/settings", Some(other), None)
            .await
            .json(),
        json!({ "overdue_minutes": 60, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
    );
    // テナントのヘッダーが無ければ 401
    assert_eq!(
        call(&app, "GET", "/api/tenko/settings", None, None)
            .await
            .status,
        401
    );
    assert!(app.logs().is_empty());
}

/// 許容幅外のときの動き (3 択) と旧 bool の互換: 新しい値は旧列も揃え、旧 bool の false は auto_remote だけを
/// interrupt に戻す (古い画面が cancel を潰さない)。3 値以外は 400
#[tokio::test]
async fn settings_out_of_range_action_and_legacy_bool() {
    let app = app().await;
    let t = tenant().await;
    let put = |body: Value| {
        let app = &app;
        async move {
            let r = call(app, "PUT", "/api/tenko/settings", Some(t), Some(body)).await;
            (r.status, r.json())
        }
    };
    let expect = |remote: bool, action: &str| {
        (
            200,
            json!({ "overdue_minutes": 60, "vitals_auto_remote": remote, "vitals_out_of_range_action": action, "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null }),
        )
    };

    // 行が無いところへ旧 bool の true → auto_remote
    assert_eq!(
        put(json!({ "overdue_minutes": 60, "vitals_auto_remote": true })).await,
        expect(true, "auto_remote")
    );
    // 新しい値: 旧列も揃える
    for (action, remote) in [
        ("cancel", false),
        ("auto_remote", true),
        ("interrupt", false),
        ("cancel", false),
    ] {
        assert_eq!(
            put(json!({ "overdue_minutes": 60, "vitals_out_of_range_action": action })).await,
            expect(remote, action),
            "{action}"
        );
    }
    // cancel のときの旧 bool の false は cancel のまま
    assert_eq!(
        put(json!({ "overdue_minutes": 60, "vitals_auto_remote": false })).await,
        expect(false, "cancel")
    );
    // 分数だけ (どちらも無い) は今の値のまま
    assert_eq!(
        put(json!({ "overdue_minutes": 60 })).await,
        expect(false, "cancel")
    );
    // 旧 bool の true は cancel からでも auto_remote へ、続く false は interrupt へ戻す
    assert_eq!(
        put(json!({ "overdue_minutes": 60, "vitals_auto_remote": true })).await,
        expect(true, "auto_remote")
    );
    assert_eq!(
        put(json!({ "overdue_minutes": 60, "vitals_auto_remote": false })).await,
        expect(false, "interrupt")
    );
    // 両方来たら新しい値が勝つ
    assert_eq!(
        put(json!({ "overdue_minutes": 60, "vitals_out_of_range_action": "cancel", "vitals_auto_remote": true })).await,
        expect(false, "cancel")
    );
    // 3 値以外・型違いは 400 で、保存されない
    for bad in [json!("stop"), json!(""), json!(1), json!(null)] {
        let (status, body) =
            put(json!({ "overdue_minutes": 60, "vitals_out_of_range_action": bad })).await;
        if bad.is_null() {
            // null は省略と同じ (今の値のまま)
            assert_eq!((status, body), expect(false, "cancel"));
        } else {
            assert_eq!(
                (status, body["error"].clone()),
                (400, json!("invalid_body")),
                "{bad}"
            );
        }
    }
    assert_eq!(
        call(&app, "GET", "/api/tenko/settings", Some(t), None)
            .await
            .json(),
        expect(false, "cancel").1
    );
    // 新しい値で入れた行 (旧 bool なし) も
    let fresh = tenant().await;
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(fresh),
        Some(json!({ "overdue_minutes": 60, "vitals_out_of_range_action": "cancel" })),
    )
    .await;
    assert_eq!((r.status, r.json()), expect(false, "cancel"));
    assert!(app.logs().is_empty());
}

/// 遠隔点呼の指示事項 (alc-migrations 300): 前後の空白を除いて保存 (改行は残す)、送らない・null = 今のまま、空 = NULL (既定の文へ戻す)。
/// ほかの設定を変えない。ほかのテナントには出ない
#[tokio::test]
async fn settings_remote_instruction() {
    let app = app().await;
    let t = tenant().await;
    let mut got = Vec::new();
    for body in [
        // 行が無いところへ INSERT
        json!({ "overdue_minutes": 30, "vitals_cancel_reason": "中止の理由", "remote_instruction": " 雪道に注意\n車間距離を取る " }),
        json!({ "overdue_minutes": 30 }),
        json!({ "overdue_minutes": 30, "remote_instruction": null }),
        json!({ "overdue_minutes": 30, "remote_instruction": "速度を守る" }),
        json!({ "overdue_minutes": 30, "remote_instruction": "  " }),
    ] {
        let r = call(&app, "PUT", "/api/tenko/settings", Some(t), Some(body)).await;
        assert_eq!(r.status, 200);
        let v = r.json();
        assert_eq!(v["vitals_cancel_reason"], "中止の理由");
        let read = call(&app, "GET", "/api/tenko/settings", Some(t), None).await;
        assert_eq!(read.json(), v);
        got.push(v["remote_instruction"].clone());
    }
    assert_eq!(
        got,
        [
            json!("雪道に注意\n車間距離を取る"),
            json!("雪道に注意\n車間距離を取る"),
            json!("雪道に注意\n車間距離を取る"),
            json!("速度を守る"),
            json!(null),
        ]
    );
    let other = call(
        &app,
        "GET",
        "/api/tenko/settings",
        Some(tenant().await),
        None,
    )
    .await;
    assert_eq!(other.json()["remote_instruction"], json!(null));
}

/// ダッシュボードの超過の一覧は通知と同じ規則: テナントの分数 (行が無ければ 60)、完了していない予定
/// (未消費、または消費したセッションが completed・cancelled 以外)
/// 中止 (`cancel`) で自動で中断で終了にした点呼の理由・代替措置 (alc-migrations 265): 送らない・null = 今のまま、
/// 空 (空白だけ) = NULL (既定の文へ戻す)、文 = 前後の空白を除いて保存。行が無いところへの INSERT も同じ
#[tokio::test]
async fn settings_cancel_reason_and_measure() {
    let app = app().await;
    let t = tenant().await;
    let put = |tenant: Uuid, body: Value| {
        let app = &app;
        async move {
            let r = call(app, "PUT", "/api/tenko/settings", Some(tenant), Some(body)).await;
            assert_eq!(r.status, 200);
            let v = r.json();
            (
                v["vitals_cancel_reason"].clone(),
                v["vitals_cancel_alternative_measure"].clone(),
            )
        }
    };

    // 行が無いところへ INSERT: 文は前後の空白を除いて保存、空白だけは NULL
    assert_eq!(
        put(
            t,
            json!({ "overdue_minutes": 60, "vitals_cancel_reason": "  体温が外れたため中止 ", "vitals_cancel_alternative_measure": " " })
        )
        .await,
        (json!("体温が外れたため中止"), json!(null))
    );
    // 送らない (古い画面) = 今のまま
    assert_eq!(
        put(t, json!({ "overdue_minutes": 30 })).await,
        (json!("体温が外れたため中止"), json!(null))
    );
    // null も今のまま
    assert_eq!(
        put(
            t,
            json!({ "overdue_minutes": 30, "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": "別の乗務員に交替" })
        )
        .await,
        (json!("体温が外れたため中止"), json!("別の乗務員に交替"))
    );
    // 空文字 = NULL (既定の文へ戻す)。片方だけ
    assert_eq!(
        put(
            t,
            json!({ "overdue_minutes": 30, "vitals_cancel_reason": "" })
        )
        .await,
        (json!(null), json!("別の乗務員に交替"))
    );
    // GET も同じ値
    let got = call(&app, "GET", "/api/tenko/settings", Some(t), None)
        .await
        .json();
    assert_eq!(
        got,
        json!({ "overdue_minutes": 30, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt", "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": "別の乗務員に交替", "post_operation_overdue_notify": null, "post_operation_offset_minutes": null, "remote_instruction": null })
    );
    // 型違いは 400
    let r = call(
        &app,
        "PUT",
        "/api/tenko/settings",
        Some(t),
        Some(json!({ "overdue_minutes": 30, "vitals_cancel_reason": 1 })),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("invalid_body"))
    );
    // 行が無いところへ送らない INSERT は両方 NULL
    let fresh = tenant().await;
    assert_eq!(
        put(fresh, json!({ "overdue_minutes": 60 })).await,
        (json!(null), json!(null))
    );
    assert!(app.logs().is_empty());
}

#[tokio::test]
async fn dashboard_overdue_follows_tenant_minutes_and_unfinished_sessions() {
    let app = app().await;
    let t = tenant().await;
    let short = tenant().await;
    let e = employee(t, "超過 太郎").await;
    let e2 = employee(short, "短い 次郎").await;
    let su = admin().await;
    let add = |t: Uuid, e: Uuid, ago: &'static str, session: Option<Uuid>| {
        let su = &su;
        async move {
            su.query_one(
                &format!("INSERT INTO alc_api.tenko_schedules (tenant_id, employee_id, tenko_type, responsible_manager_name, scheduled_at, consumed, consumed_by_session_id) VALUES ($1, $2, 'post_operation', 'm', now() - interval '{ago}', $3, $4) RETURNING id"),
                &[&t, &e, &session.is_some(), &session],
            )
            .await
            .unwrap()
            .get::<_, Uuid>(0)
        }
    };
    // 既定の 60 分: 2 時間前は超過、30 分前は超過でない
    let late = add(t, e, "2 hours", None).await;
    add(t, e, "30 minutes", None).await;
    // 消費済み: 中断中は超過、完了は超過でない
    let s_int = session(t, e, "自動点呼", "interrupted", false, None).await;
    let interrupted = add(t, e, "3 hours", Some(s_int)).await;
    let s_done = session(t, e, "自動点呼", "completed", false, None).await;
    add(t, e, "4 hours", Some(s_done)).await;
    // 消費済み: 中断で終了 (`interrupt_closed_at`) は終わっているので超過でない
    let s_closed = session(t, e, "自動点呼", "interrupted", false, None).await;
    su.execute(
        "UPDATE alc_api.tenko_sessions SET interrupt_closed_at = now() WHERE id = $1",
        &[&s_closed],
    )
    .await
    .unwrap();
    add(t, e, "5 hours", Some(s_closed)).await;
    // 子の点呼で続けた親 (`parent_session_id` でこの行を指す子がいる) は中断中に数えない
    let s_parent = session(t, e, "自動点呼", "interrupted", false, None).await;
    let s_child = session(t, e, "自動点呼", "completed", false, None).await;
    su.execute(
        "UPDATE alc_api.tenko_sessions SET parent_session_id = $1 WHERE id = $2",
        &[&s_parent, &s_child],
    )
    .await
    .unwrap();
    // 10 分の設定のテナント: 20 分前は超過
    su.execute(
        "INSERT INTO alc_api.tenko_settings (tenant_id, overdue_minutes) VALUES ($1, 10)",
        &[&short],
    )
    .await
    .unwrap();
    let short_late = add(short, e2, "20 minutes", None).await;

    let ids = |v: &Value| -> Vec<String> {
        v["overdue_schedules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let v = call(&app, "GET", "/api/tenko/dashboard", Some(t), None)
        .await
        .json();
    // 古い順 (中断中の 3 時間前 → 2 時間前)。中断で終了の 5 時間前は入らない
    assert_eq!(ids(&v), vec![interrupted.to_string(), late.to_string()]);
    // 中断中は s_int だけ (中断で終了・子で続けた親は数えない)
    assert_eq!(v["interrupted_sessions"], json!(1));
    let v = call(&app, "GET", "/api/tenko/dashboard", Some(short), None)
        .await
        .json();
    assert_eq!(ids(&v), vec![short_late.to_string()]);
}

/// 予定ごとの「予定超過を通知する」印 (migration 266、Refs ippoan/alc-app#676): 作成で省けば true・渡せばその値 (一括も)、
/// 一覧に出る。更新で省けば今のまま。印だけの更新は消費済みの予定にも効き、印以外を含む更新は消費済みなら 404 のまま。
/// 印が false の予定はダッシュボードの超過の一覧に入らない
#[tokio::test]
async fn schedule_overdue_notify_flag() {
    let app = app().await;
    let t = tenant().await;
    let e = employee(t, "印 太郎").await;

    let got = call(
        &app,
        "POST",
        "/api/tenko/schedules",
        Some(t),
        Some(body(e, "pre_operation", "2026-10-28T00:00:00Z", Some("x"))),
    )
    .await;
    assert_eq!(got.status, 201);
    assert_eq!(got.json()["overdue_notify"], true);
    let pre_id = got.json()["id"].as_str().unwrap().to_owned();

    let mut post = body(e, "post_operation", "2026-10-28T08:00:00Z", None);
    post["overdue_notify"] = json!(false);
    let batch = call(
        &app,
        "POST",
        "/api/tenko/schedules/batch",
        Some(t),
        Some(
            json!({ "schedules": [body(e, "post_operation", "2026-10-29T00:00:00Z", None), post] }),
        ),
    )
    .await;
    assert_eq!(batch.status, 201);
    assert_eq!(batch.json()[0]["overdue_notify"], true);
    assert_eq!(batch.json()[1]["overdue_notify"], false);
    let post_id = batch.json()[1]["id"].as_str().unwrap().to_owned();

    // 一覧にも出る
    let list = call(&app, "GET", "/api/tenko/schedules", Some(t), None)
        .await
        .json();
    let flag = |id: &str| {
        list["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == json!(id))
            .unwrap()["overdue_notify"]
            .clone()
    };
    assert_eq!(flag(&pre_id), json!(true));
    assert_eq!(flag(&post_id), json!(false));

    // 更新: 省けば今のまま、渡せば変わる
    let put = |id: String, b: Value| {
        let app = &app;
        async move {
            call(
                app,
                "PUT",
                &format!("/api/tenko/schedules/{id}"),
                Some(t),
                Some(b),
            )
            .await
        }
    };
    let keep = put(post_id.clone(), json!({ "instruction": "y" })).await;
    assert_eq!(keep.json()["overdue_notify"], false);
    let on = put(post_id.clone(), json!({ "overdue_notify": true })).await;
    assert_eq!(
        (on.status, on.json()["overdue_notify"].clone()),
        (200, json!(true))
    );

    // 消費済み: 印だけの更新は効く、印以外を含む更新・空の更新は 404
    admin()
        .await
        .execute(
            "UPDATE alc_api.tenko_schedules SET consumed = TRUE WHERE id = $1",
            &[&Uuid::parse_str(&pre_id).unwrap()],
        )
        .await
        .unwrap();
    let off = put(pre_id.clone(), json!({ "overdue_notify": false })).await;
    assert_eq!(
        (
            off.status,
            off.json()["overdue_notify"].clone(),
            off.json()["consumed"].clone()
        ),
        (200, json!(false), json!(true))
    );
    for b in [
        json!({ "overdue_notify": true, "instruction": "z" }),
        json!({}),
        json!({ "overdue_notify": null }),
    ] {
        assert_eq!(put(pre_id.clone(), b).await.status, 404);
    }
    // 別のテナントの予定の印は変えられない
    let other = tenant().await;
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/api/tenko/schedules/{pre_id}"),
            Some(other),
            Some(json!({ "overdue_notify": true }))
        )
        .await
        .status,
        404
    );

    // ダッシュボード: 印が false の超過した予定は一覧に入らない
    let d = tenant().await;
    let de = employee(d, "一覧 次郎").await;
    let su = admin().await;
    let mut ids = Vec::new();
    for notify in [true, false] {
        let id: Uuid = su
            .query_one(
                "INSERT INTO alc_api.tenko_schedules (tenant_id, employee_id, tenko_type, responsible_manager_name, scheduled_at, overdue_notify) \
                 VALUES ($1, $2, 'post_operation', 'm', now() - interval '2 hours', $3) RETURNING id",
                &[&d, &de, &notify],
            )
            .await
            .unwrap()
            .get(0);
        ids.push(id);
    }
    let v = call(&app, "GET", "/api/tenko/dashboard", Some(d), None)
        .await
        .json();
    let overdue: Vec<Value> = v["overdue_schedules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].clone())
        .collect();
    assert_eq!(overdue, vec![json!(ids[0])]);
    assert!(app.logs().is_empty());
}

/// 業務後の予定の初期値の企業設定 (migration 266): 行が無ければ両方 null (= 既定)。送らなければ今のまま、null で NULL、
/// 値でその値。分数は 1〜1440 (外れは 400)
#[tokio::test]
async fn settings_post_operation_defaults() {
    let app = app().await;
    let t = tenant().await;
    let put = |b: Value| {
        let app = &app;
        async move { call(app, "PUT", "/api/tenko/settings", Some(t), Some(b)).await }
    };
    let get = || {
        let app = &app;
        async move {
            call(app, "GET", "/api/tenko/settings", Some(t), None)
                .await
                .json()
        }
    };
    let pair = |v: &Value| {
        (
            v["post_operation_overdue_notify"].clone(),
            v["post_operation_offset_minutes"].clone(),
        )
    };
    assert_eq!(pair(&get().await), (json!(null), json!(null)));

    // 行が無いところへ送らずに作る → NULL のまま
    let r = put(json!({ "overdue_minutes": 60 })).await;
    assert_eq!(r.status, 200);
    assert_eq!(pair(&r.json()), (json!(null), json!(null)));

    let r = put(json!({
        "overdue_minutes": 60,
        "post_operation_overdue_notify": false,
        "post_operation_offset_minutes": 600,
    }))
    .await;
    assert_eq!(pair(&r.json()), (json!(false), json!(600)));
    // 送らなければ今のまま
    let r = put(json!({ "overdue_minutes": 30 })).await;
    assert_eq!(pair(&r.json()), (json!(false), json!(600)));
    assert_eq!(pair(&get().await), (json!(false), json!(600)));
    // 片方だけ null で NULL へ
    let r = put(json!({ "overdue_minutes": 30, "post_operation_overdue_notify": null })).await;
    assert_eq!(pair(&r.json()), (json!(null), json!(600)));
    let r = put(json!({ "overdue_minutes": 30, "post_operation_offset_minutes": null, "remote_instruction": null })).await;
    assert_eq!(pair(&r.json()), (json!(null), json!(null)));
    // 範囲 (端は通る、外れは 400 で変えない)
    for ok in [1, 1440] {
        let r = put(json!({ "overdue_minutes": 30, "post_operation_offset_minutes": ok })).await;
        assert_eq!(r.json()["post_operation_offset_minutes"], json!(ok));
    }
    for bad in [json!(0), json!(1441), json!(-5)] {
        let r = put(json!({ "overdue_minutes": 30, "post_operation_offset_minutes": bad })).await;
        assert_eq!(r.status, 400);
        assert_eq!(
            r.json(),
            json!({ "error": "invalid_post_operation_offset_minutes" })
        );
    }
    assert_eq!(get().await["post_operation_offset_minutes"], json!(1440));
    // 読めない型は 400 invalid_body
    let r = put(json!({ "overdue_minutes": 30, "post_operation_overdue_notify": "yes" })).await;
    assert_eq!(r.json(), json!({ "error": "invalid_body" }));
    assert!(app.logs().is_empty());
}
