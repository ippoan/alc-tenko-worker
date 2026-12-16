//! 点呼の節目の webhook を、ほかの worker から預かる口 (Refs ippoan/rust-alc-api#680)。
//!
//! 点呼の記録の入口を測定の口 (ippoan/alc-measurements-worker) へ一本化すると、段 (アルコール検知・運行報告・中断・
//! 日常点検 NG) を進める worker が測定の口になる。送信 (署名・再送・配信の記録) は [`crate::deliver`] の 1 か所に置いたまま
//! にするため、測定の口は commit の後に Service Binding でここへ渡す。
//!
//! - `POST /internal/webhooks/fire` (`X-Tenant-ID` が要る) — 本文 `{"event_type", "payload"}`。積んで 202 を返す。
//!   送るのは worker が応答の後に `ctx.wait_until` で ([`crate::deliver::Outbox`] の控え)
//!
//! **`/api` の下に置かない。** auth-worker は `/api/...` の path だけを Service Binding に渡すので、この口には外から届かない
//! (この worker の入口は Service Binding だけ)。auth-worker の振り分けの表にも載せない。
//!
//! 受ける種類は [`EVENT_TYPES`] の 12 だけ。payload の `tenant_id` はヘッダーのテナントと同じでなければ 400
//! (別のテナントの送り先へ本文を渡さない)。**dev端末の要求 (`X-Device-Dev: 1`) は 202 で受けて積まない** (段の口と同じ)。
//!
//! 積んだ控えのうち中断 (`tenko_interrupted`)・日常点検の NG (`inspection_ng`) は、webhook に加えて notify のグループ
//! 「点呼の異常」へメールでも知らせる (worker が応答の後に [`crate::mail::notify_all`] で送る。Refs ippoan/alc-app#676)。
//! tenant の一致と dev端末の除外を通ったものだけが積まれるので、dev端末の要求からはメールも送らない。
//! IT点呼 の着信 (`it_tenko_pending`。測定の口が判定待ちの IT点呼 を新しく作ったとき。Refs ippoan/alc-app-s3#352) は
//! メールだけで知らせる (webhook の設定の種類に無い)。遠隔点呼への切り替え (`tenko_escalated`。自動点呼で血圧・体温が
//! 平時の値の許容幅を外れ、測定の口が遠隔点呼へ切り替えたとき)・遠隔点呼 の着信 (`remote_tenko_pending`)・IT点呼・遠隔点呼 の
//! 判定 (`tenko_judged`) も同じくメールだけ (宛先のグループは [`crate::mail::route`])。
//! 点呼の完了 (`tenko_completed`)・取消 (`tenko_cancelled`)・安全運転の判定の不合格 (`safety_judgment_fail`)・機器故障
//! (`equipment_failure`) は webhook とメールの両方 (メールは「通常点呼通知」・「点呼の異常」・「機器故障」のグループ)。
//! 同じ出来事でメールを 1 通にするため、payload の一番外の `mail` が false の控えはメールだけ送らない
//! ([`crate::mail::mail_wanted`]。webhook の本文からはその鍵を外す)。

use alc_core_wasm::{DeviceDevSlot, TenantId};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::Value;

use crate::deliver::Event;
use crate::AppState;

/// 預かる種類 (段の口が送るもの。予定超過 `tenko_overdue` はこの worker の定時実行が送るので入れない)。
/// `it_tenko_pending` (IT点呼 の着信)・`tenko_escalated` (遠隔点呼への切り替え)・`remote_tenko_pending` (遠隔点呼 の着信)・
/// `tenko_judged` (IT点呼・遠隔点呼 の判定) はメールだけ
/// ([`crate::mail::MAIL_ONLY`]。webhook は送らない)。完了・取消・安全運転の判定の不合格・機器故障は webhook とメールの両方
pub const EVENT_TYPES: [&str; 12] = [
    "alcohol_detected",
    "report_submitted",
    "tenko_interrupted",
    "inspection_ng",
    crate::mail::IT_TENKO_PENDING,
    crate::mail::TENKO_ESCALATED,
    crate::mail::REMOTE_TENKO_PENDING,
    crate::mail::TENKO_JUDGED,
    crate::mail::TENKO_COMPLETED,
    crate::mail::TENKO_CANCELLED,
    crate::mail::SAFETY_JUDGMENT_FAIL,
    crate::mail::EQUIPMENT_FAILURE,
];

/// `POST /internal/webhooks/fire` の本文
#[derive(Debug, Deserialize)]
pub struct Fire {
    pub event_type: String,
    pub payload: Value,
}

pub fn router() -> Router<AppState> {
    Router::new().route("/webhooks/fire", post(fire_handler))
}

async fn fire_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    Extension(dev): Extension<DeviceDevSlot>,
    Json(body): Json<Fire>,
) -> StatusCode {
    let Some(event_type) = EVENT_TYPES.into_iter().find(|t| *t == body.event_type) else {
        return StatusCode::BAD_REQUEST;
    };
    if body.payload.get("tenant_id").and_then(Value::as_str) != Some(&tenant_id.to_string()) {
        return StatusCode::BAD_REQUEST;
    }
    if !dev.get() {
        state
            .outbox
            .push(tenant_id, Event::new(event_type, body.payload));
    }
    StatusCode::ACCEPTED
}
