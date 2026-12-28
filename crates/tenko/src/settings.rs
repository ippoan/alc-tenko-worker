//! 点呼の設定 (alc-migrations 204 の `tenko_settings`。テナントに 1 行)。予定超過とする分数 (自動点呼機器の認定要件の
//! 業務前 十九・業務後 十)。超過の確認 ([`crate::overdue`]) がこの値を使う。rust-alc-api には無い口。
//!
//! - `GET /tenko/settings` — `{"overdue_minutes": 60, "vitals_auto_remote": false, "vitals_out_of_range_action": "interrupt",
//!   "vitals_cancel_reason": null, "vitals_cancel_alternative_measure": null, "remote_instruction": null, ...}`。
//!   行が無ければ既定の [`DEFAULT_OVERDUE_MINUTES`]・`false`・`"interrupt"`・`null`・`null`
//! - `PUT /tenko/settings` — 本文 `{"overdue_minutes": N, "vitals_out_of_range_action": "...", "vitals_auto_remote": bool}`
//!   (N は 1〜1440 の整数) で置き換える (upsert)。後ろの 2 つは省略できる (どちらも無ければ今の値のまま)。応答は保存後の設定。
//!   外れた値・読めない本文 (3 値以外の `vitals_out_of_range_action` を含む) は 400 `{"error": "<語>"}`
//!
//! `vitals_out_of_range_action` (alc-migrations 260) は企業設定「体温・血圧が許容幅外のときの動き」の 3 択
//! (measurements-worker が読む):
//! - `interrupt` — 点呼を中断してキオスクで遠隔点呼へ移行/中断を選ばせる
//! - `auto_remote` — 中断せず遠隔点呼へ移る
//! - `cancel` — 選ばせず中断で終える (サーバーの記録は `interrupt` と同じ)
//!
//! 旧列 `vitals_auto_remote` (alc-migrations 258) は DB では使わない (alc-migrations 261 で消す)。API の `vitals_auto_remote` (bool) は
//! 古い画面 (PWA のキャッシュ) のための互換の欄で、DB には持たず新列から作る (= `vitals_out_of_range_action == "auto_remote"`)。
//! PUT の旧 bool は新列の決め方にだけ使う:
//! - 新しい値が来たらそれが勝つ
//! - 旧 bool だけ来たら `true` は `auto_remote`。`false` は今の新列が `auto_remote` のときだけ `interrupt` に戻し、
//!   `interrupt`・`cancel` はそのまま (古い画面が `cancel` を `interrupt` に戻さないため)
//!
//! `vitals_cancel_reason`・`vitals_cancel_alternative_measure` (alc-migrations 265) は、`cancel` で自動で「中断で終了」にした点呼に
//! measurements-worker が入れる理由と代替措置 (業務前 二十・二十三 のタ)。NULL = 既定の文 (measurements-worker が持つ)。PUT は:
//! - 項目を送らない・`null` — 今の値のまま (古い画面)
//! - 送る — 前後の空白を除いて空なら NULL (既定の文へ戻す)、空でなければその文
//!
//! `remote_instruction` (alc-migrations 300、Refs ippoan/alc-app#1317) は、遠隔点呼で始める業務前の点呼の指示事項のうち全員に共通の文
//! (点呼受付で登録する。乗務員ごとの文は [`crate::employee_instructions`])。measurements-worker が点呼の開始で点呼へ写す。NULL = 未登録。
//! 変えたら履歴 ([`crate::instruction_history`]) に残す。PUT の扱いは `vitals_cancel_reason` と同じ (送らない・`null` = 今のまま、空 = NULL へ戻す)
//!
//! 業務後の予定の初期値 (alc-migrations 266、Refs ippoan/alc-app#676。業務前の予定を作るときに業務後の予定も一緒に作る画面が読む):
//! - `post_operation_overdue_notify` — 業務後の予定の「予定超過を通知する」の初期値。NULL = true ([`DEFAULT_POST_OPERATION_OVERDUE_NOTIFY`])
//! - `post_operation_offset_minutes` — 業務後の予定の時刻の初期値 = 業務前の時刻 + この分数。NULL = 480
//!   ([`DEFAULT_POST_OPERATION_OFFSET_MINUTES`])。1〜1440 (外れは 400 `invalid_post_operation_offset_minutes`)
//!
//! GET はどちらも列の値のまま返す (NULL は `null` = 既定)。PUT は 項目を送らない = 今の値のまま / `null` = NULL (既定へ戻す) / 値 = その値。
//!
//! 権限は予定 ([`crate::schedules`]) の口と同じ (テナントのヘッダーだけ。auth-worker が役割を見て通す)。この表は dev の軸を持たない。

use alc_core_wasm::TenantId;
use alc_worker_db::{PgClient, TxOutput};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::instruction_history::{change_common, Actor};
use crate::overdue::DEFAULT_OVERDUE_MINUTES;
use crate::phone_calls::User;
use crate::AppState;

/// 分数の範囲 (表の CHECK と同じ)
pub const MIN_OVERDUE_MINUTES: i32 = 1;
pub const MAX_OVERDUE_MINUTES: i32 = 1440;

/// 業務後の予定の「予定超過を通知する」の初期値 (列が NULL のとき)
pub const DEFAULT_POST_OPERATION_OVERDUE_NOTIFY: bool = true;
/// 業務後の予定の時刻の初期値 = 業務前の時刻 + この分数 (列が NULL のとき)
pub const DEFAULT_POST_OPERATION_OFFSET_MINUTES: i32 = 480;
/// 業務後の予定の分数の範囲 (表の CHECK と同じ)
pub const MIN_POST_OPERATION_OFFSET_MINUTES: i32 = 1;
pub const MAX_POST_OPERATION_OFFSET_MINUTES: i32 = 1440;

/// GET の応答と PUT の応答
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TenkoSettings {
    pub overdue_minutes: i32,
    /// 古い画面のための互換の欄。DB の列ではなく `vitals_out_of_range_action` から作る
    pub vitals_auto_remote: bool,
    pub vitals_out_of_range_action: String,
    /// `cancel` で自動で中断で終了にした点呼の理由 (NULL = 既定の文)
    pub vitals_cancel_reason: Option<String>,
    /// 同じく代替措置 (NULL = 既定の文)
    pub vitals_cancel_alternative_measure: Option<String>,
    /// 業務後の予定の「予定超過を通知する」の初期値 (NULL = true)
    pub post_operation_overdue_notify: Option<bool>,
    /// 業務後の予定の時刻の初期値 = 業務前の時刻 + この分数 (NULL = 480)
    pub post_operation_offset_minutes: Option<i32>,
    /// 遠隔点呼で始める業務前の点呼の指示事項のうち全員に共通の文 (NULL = 未登録)
    pub remote_instruction: Option<String>,
}

impl TenkoSettings {
    /// DB の列から作る (`vitals_auto_remote` は新列から導く)
    pub fn new(overdue_minutes: i32, vitals_out_of_range_action: String) -> Self {
        Self {
            overdue_minutes,
            vitals_auto_remote: vitals_out_of_range_action == OutOfRangeAction::AutoRemote.as_str(),
            vitals_out_of_range_action,
            vitals_cancel_reason: None,
            vitals_cancel_alternative_measure: None,
            post_operation_overdue_notify: None,
            post_operation_offset_minutes: None,
            remote_instruction: None,
        }
    }

    fn from_row(r: &tokio_postgres::Row) -> Self {
        Self {
            vitals_cancel_reason: r.get(2),
            vitals_cancel_alternative_measure: r.get(3),
            post_operation_overdue_notify: r.get(4),
            post_operation_offset_minutes: r.get(5),
            remote_instruction: r.get(6),
            ..Self::new(r.get(0), r.get(1))
        }
    }
}

/// 許容幅外のときの動き (表の CHECK と同じ 3 値)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutOfRangeAction {
    Interrupt,
    AutoRemote,
    Cancel,
}

impl OutOfRangeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::AutoRemote => "auto_remote",
            Self::Cancel => "cancel",
        }
    }
}

/// PUT の本文。後ろの 2 つの省略は「今の値のまま」(書き方はモジュールの doc)
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TenkoSettingsInput {
    pub overdue_minutes: i32,
    #[serde(default)]
    pub vitals_out_of_range_action: Option<OutOfRangeAction>,
    #[serde(default)]
    pub vitals_auto_remote: Option<bool>,
    /// 送らない・null = 今のまま。空 (空白だけ) = NULL へ戻す
    #[serde(default)]
    pub vitals_cancel_reason: Option<String>,
    /// 同上
    #[serde(default)]
    pub vitals_cancel_alternative_measure: Option<String>,
    /// 送らない = `None` (今のまま)、`null` = `Some(None)` (NULL へ戻す)、値 = `Some(Some(値))`
    #[serde(default, deserialize_with = "present")]
    pub post_operation_overdue_notify: Option<Option<bool>>,
    /// 同上。値は 1〜1440
    #[serde(default, deserialize_with = "present")]
    pub post_operation_offset_minutes: Option<Option<i32>>,
    /// 送らない・null = 今のまま。空 (空白だけ) = NULL へ戻す
    #[serde(default)]
    pub remote_instruction: Option<String>,
}

/// 来ていた欄を `Some` で包む (`null` も「来ていた」として `Some(None)` にする)。来ていなければ `#[serde(default)]` の `None`
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// 業務後の予定の分数が範囲内か (送らない・null は通す)
pub fn valid_post_operation_offset(v: Option<Option<i32>>) -> bool {
    v.flatten().is_none_or(|n| {
        (MIN_POST_OPERATION_OFFSET_MINUTES..=MAX_POST_OPERATION_OFFSET_MINUTES).contains(&n)
    })
}

/// PUT の任意の欄 (分数のほか)。どれも None = 今の値のまま
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    pub action: Option<OutOfRangeAction>,
    pub legacy_auto_remote: Option<bool>,
    pub cancel_reason: Option<String>,
    pub cancel_alternative_measure: Option<String>,
    /// 送らない = None (今のまま)、Some(None) = NULL、Some(Some) = その値
    pub post_operation_overdue_notify: Option<Option<bool>>,
    pub post_operation_offset_minutes: Option<Option<i32>>,
    pub remote_instruction: Option<String>,
}

impl TxOutput for TenkoSettings {}

pub mod sql {
    /// $1 tenant_id
    pub const GET: &str = "SELECT overdue_minutes, vitals_out_of_range_action, \
         vitals_cancel_reason, vitals_cancel_alternative_measure, \
         post_operation_overdue_notify, post_operation_offset_minutes, remote_instruction \
         FROM alc_api.tenko_settings WHERE tenant_id = $1";

    /// $1 tenant_id / $2 overdue_minutes / $3 vitals_out_of_range_action / $4 API の旧 bool
    /// ($3・$4 とも NULL = 今の値のまま。行が無ければ interrupt)。$3 が $4 より優先。
    /// 旧 bool の false は、今の新列が auto_remote のときだけ interrupt に戻す (cancel を潰さない)。
    /// $5 vitals_cancel_reason / $6 vitals_cancel_alternative_measure: NULL = 今の値のまま、
    /// それ以外は前後の空白を除いて空なら NULL (既定の文へ戻す)。
    /// $7 post_operation_overdue_notify を送ったか / $8 その値 / $9 post_operation_offset_minutes を送ったか / $10 その値
    /// (送っていなければ今の値のまま、送った null は NULL)。$11 remote_instruction: $5・$6 と同じ
    pub const UPSERT: &str = "INSERT INTO alc_api.tenko_settings AS s \
         (tenant_id, overdue_minutes, vitals_out_of_range_action, \
         vitals_cancel_reason, vitals_cancel_alternative_measure, \
         post_operation_overdue_notify, post_operation_offset_minutes, remote_instruction) \
         VALUES ($1, $2, COALESCE($3, CASE WHEN $4 THEN 'auto_remote' ELSE 'interrupt' END), \
         NULLIF(btrim($5), ''), NULLIF(btrim($6), ''), $8, $10, NULLIF(btrim($11), '')) \
         ON CONFLICT (tenant_id) DO UPDATE SET overdue_minutes = EXCLUDED.overdue_minutes, \
         vitals_out_of_range_action = COALESCE($3, CASE WHEN $4 THEN 'auto_remote' \
         WHEN NOT $4 AND s.vitals_out_of_range_action = 'auto_remote' THEN 'interrupt' \
         ELSE s.vitals_out_of_range_action END), \
         vitals_cancel_reason = CASE WHEN $5 IS NULL THEN s.vitals_cancel_reason \
         ELSE NULLIF(btrim($5), '') END, \
         vitals_cancel_alternative_measure = CASE WHEN $6 IS NULL THEN s.vitals_cancel_alternative_measure \
         ELSE NULLIF(btrim($6), '') END, \
         post_operation_overdue_notify = CASE WHEN $7 THEN $8 ELSE s.post_operation_overdue_notify END, \
         post_operation_offset_minutes = CASE WHEN $9 THEN $10 ELSE s.post_operation_offset_minutes END, \
         remote_instruction = CASE WHEN $11 IS NULL THEN s.remote_instruction \
         ELSE NULLIF(btrim($11), '') END, \
         updated_at = NOW() \
         RETURNING overdue_minutes, vitals_out_of_range_action, \
         vitals_cancel_reason, vitals_cancel_alternative_measure, \
         post_operation_overdue_notify, post_operation_offset_minutes, remote_instruction";
}

pub async fn get_settings(pg: &mut PgClient, tenant_id: Uuid) -> Result<TenkoSettings, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let row = tx
                .query_typed_opt(sql::GET, &[(&tenant_id, Type::UUID)])
                .await?;
            Ok(row.map_or(
                TenkoSettings::new(
                    DEFAULT_OVERDUE_MINUTES,
                    OutOfRangeAction::Interrupt.as_str().to_owned(),
                ),
                |r| TenkoSettings::from_row(&r),
            ))
        })
    })
    .await
}

pub async fn put_settings(
    pg: &mut PgClient,
    tenant_id: Uuid,
    overdue_minutes: i32,
    patch: SettingsPatch,
    actor: Actor,
) -> Result<TenkoSettings, Error> {
    let SettingsPatch {
        action,
        legacy_auto_remote,
        cancel_reason,
        cancel_alternative_measure,
        post_operation_overdue_notify,
        post_operation_offset_minutes,
        remote_instruction,
    } = patch;
    let action: Option<&'static str> = action.map(OutOfRangeAction::as_str);
    let notify_sent = post_operation_overdue_notify.is_some();
    let notify = post_operation_overdue_notify.flatten();
    let offset_sent = post_operation_offset_minutes.is_some();
    let offset = post_operation_offset_minutes.flatten();
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            if let Some(new) = &remote_instruction {
                change_common(tx, tenant_id, new, &actor).await?;
            }
            let row = tx
                .query_typed_one(
                    sql::UPSERT,
                    &[
                        (&tenant_id, Type::UUID),
                        (&overdue_minutes, Type::INT4),
                        (&action, Type::TEXT),
                        (&legacy_auto_remote, Type::BOOL),
                        (&cancel_reason, Type::TEXT),
                        (&cancel_alternative_measure, Type::TEXT),
                        (&notify_sent, Type::BOOL),
                        (&notify, Type::BOOL),
                        (&offset_sent, Type::BOOL),
                        (&offset, Type::INT4),
                        (&remote_instruction, Type::TEXT),
                    ],
                )
                .await?;
            Ok(TenkoSettings::from_row(&row))
        })
    })
    .await
}

pub fn router() -> Router<AppState> {
    Router::new().route("/tenko/settings", get(get_handler).put(put_handler))
}

fn error(word: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": word }))).into_response()
}

async fn get_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
) -> Result<Json<TenkoSettings>, StatusCode> {
    let mut pg = state.pg.lock().await;
    get_settings(&mut pg, tenant_id)
        .await
        .map(Json)
        .map_err(|e| state.db_fail("settings get", &e))
}

async fn put_handler(
    State(state): State<AppState>,
    Extension(TenantId(tenant_id)): Extension<TenantId>,
    user: User,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<TenkoSettingsInput>(&body) else {
        return error("invalid_body");
    };
    if !(MIN_OVERDUE_MINUTES..=MAX_OVERDUE_MINUTES).contains(&body.overdue_minutes) {
        return error("invalid_overdue_minutes");
    }
    if !valid_post_operation_offset(body.post_operation_offset_minutes) {
        return error("invalid_post_operation_offset_minutes");
    }
    let mut pg = state.pg.lock().await;
    match put_settings(
        &mut pg,
        tenant_id,
        body.overdue_minutes,
        SettingsPatch {
            action: body.vitals_out_of_range_action,
            legacy_auto_remote: body.vitals_auto_remote,
            cancel_reason: body.vitals_cancel_reason,
            cancel_alternative_measure: body.vitals_cancel_alternative_measure,
            post_operation_overdue_notify: body.post_operation_overdue_notify,
            post_operation_offset_minutes: body.post_operation_offset_minutes,
            remote_instruction: body.remote_instruction,
        },
        Actor::new(&user, &headers),
    )
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => state.db_fail("settings put", &e).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_operation_fields_are_three_state() {
        let parse = |v: serde_json::Value| serde_json::from_value::<TenkoSettingsInput>(v).unwrap();
        let absent = parse(json!({ "overdue_minutes": 60 }));
        assert_eq!(absent.post_operation_overdue_notify, None);
        assert_eq!(absent.post_operation_offset_minutes, None);
        let nulls = parse(json!({
            "overdue_minutes": 60,
            "post_operation_overdue_notify": null,
            "post_operation_offset_minutes": null,
        }));
        assert_eq!(nulls.post_operation_overdue_notify, Some(None));
        assert_eq!(nulls.post_operation_offset_minutes, Some(None));
        let values = parse(json!({
            "overdue_minutes": 60,
            "post_operation_overdue_notify": false,
            "post_operation_offset_minutes": 600,
        }));
        assert_eq!(values.post_operation_overdue_notify, Some(Some(false)));
        assert_eq!(values.post_operation_offset_minutes, Some(Some(600)));

        assert!(valid_post_operation_offset(None));
        assert!(valid_post_operation_offset(Some(None)));
        assert!(valid_post_operation_offset(Some(Some(1))));
        assert!(valid_post_operation_offset(Some(Some(1440))));
        assert!(!valid_post_operation_offset(Some(Some(0))));
        assert!(!valid_post_operation_offset(Some(Some(1441))));
    }
}
