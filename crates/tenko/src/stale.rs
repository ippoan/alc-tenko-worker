//! 止まった点呼の自動取消 (Refs ippoan/alc-app#676)。途中で止まって終わらない点呼のセッションが、ダッシュボードの
//! 「進行中」に何か月も残っていた。最後の動き (`updated_at`) から [`STALE_MINUTES`] 分過ぎたものを取消にする
//! (オーナーの決定)。worker の `scheduled` (毎時 0 分) が予定超過の確認 ([`crate::overdue::run`]) の **後に** [`run`] を呼ぶ。
//!
//! 取消にするのは次の全部を満たすセッション ([`sql::CANCEL`]。テナントの横断の関数 `list_tenko_stale_tenants(int)`
//! (alc-migrations 264) も同じ条件):
//! - status が `completed`・`cancelled`・`interrupted`・`judgment_pending` 以外 (中断は「中断で終了」の操作があり、
//!   IT点呼・遠隔の判定待ちは運行管理者の判定待ち = 毎朝のまとめのメールの対象なので触らない)
//! - 最後の動きから [`STALE_MINUTES`] 分を過ぎた (セッションを動かす文はどれも `updated_at = NOW()` を書く。trigger は無い)
//! - 予定超過の通知を握りつぶさない: そのセッションを消費した予定が無いか、在れば通知済み (`overdue_notified_at`) か
//!   通知しない予定 (`overdue_notify` が false。migration 266)。取消にすると予定超過の規則
//!   ([`crate::overdue::sql::IS_OVERDUE`]) が完了に数えるため。通知しない予定は通知を待つと永久に取消されないので待たない
//!   (関数 `list_tenko_stale_tenants(int)` も 266 で同じ条件に入れ直す)
//!
//! 書く列は測定の口 (alc-measurements-worker) の取消と同じ (`status`・`cancel_reason`・`completed_at`・`updated_at`)。
//! `completed_at` を入れるので、ダッシュボードの「本日キャンセル」に数えられる。
//!
//! dev の軸: tenko_sessions の RLS は `is_dev = app.device_dev` を見るので、テナントごとの 1 つの transaction の中で
//! 本番の行 → dev の行 ([`crate::set_device_dev`]) の 2 文で取消す。ログは固定の語と件数だけ。
//! 1 つのテナントで DB が失敗しても、ログを出して次のテナントへ進む。
//!
//! 取消した**本番の**セッションごとに `tenko_cancelled` (`cancel_reason` = [`CANCEL_REASON`]) を、メール (グループ
//! 「点呼の異常」、[`crate::mail::notify`]) と webhook ([`crate::deliver::deliver`]) で送る (予定超過の確認と同じく送り終えるまで
//! 待つ)。dev の行の取消は送らない (dev端末の要求から積まないのと同じ)。payload は測定の口の点呼の節目と同じ形
//! (`event`・`timestamp` = 取消の時刻・`tenant_id`・`data`)。

use std::sync::Arc;

use alc_worker_db::{kind, PgClient, TxOutput};
use chrono::{DateTime, Utc};
use futures_util::lock::Mutex;
use serde_json::{json, Value};
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::deliver::{deliver, Event, Sender};
use crate::mail::{notify, SharedMailer, TENKO_CANCELLED};
use crate::{set_device_dev, LogSink};

/// 最後の動きから何分過ぎたら取消にするか
pub const STALE_MINUTES: i32 = 60;

/// 取消の理由 (`cancel_reason`)
pub const CANCEL_REASON: &str = "放置のため取消";

pub mod sql {
    /// 止まった点呼を持つテナント (全テナントの横断。SECURITY DEFINER の関数、alc-migrations 264。dev の行も含む。
    /// 条件は [`CANCEL`] と同じ)。$1 分数
    pub const LIST_TENANTS: &str = "SELECT t FROM alc_api.list_tenko_stale_tenants($1) AS t";

    /// 止まった点呼を取消にする (dev の軸は transaction の設定で決まる)。$1 tenant_id / $2 分数 / $3 取消の理由
    /// → id, employee_id, tenko_type, responsible_manager_name, 社員の名前, completed_at
    pub const CANCEL: &str = "UPDATE alc_api.tenko_sessions s \
         SET status = 'cancelled', cancel_reason = $3, completed_at = NOW(), updated_at = NOW() \
         WHERE s.tenant_id = $1 \
           AND s.status NOT IN ('completed', 'cancelled', 'interrupted', 'judgment_pending') \
           AND s.updated_at < NOW() - make_interval(mins => $2) \
           AND NOT EXISTS (SELECT 1 FROM alc_api.tenko_schedules sc \
               WHERE sc.tenant_id = s.tenant_id AND sc.consumed_by_session_id = s.id \
                 AND sc.overdue_notified_at IS NULL AND sc.overdue_notify) \
         RETURNING s.id, s.employee_id, s.tenko_type, s.responsible_manager_name, \
           (SELECT e.name FROM alc_api.employees e WHERE e.id = s.employee_id AND e.tenant_id = s.tenant_id), \
           s.completed_at";
}

/// 取消にした本番のセッション 1 件
#[derive(Debug, Clone, PartialEq)]
pub struct Cancelled {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub tenko_type: String,
    pub responsible_manager_name: Option<String>,
    pub employee_name: Option<String>,
    pub completed_at: DateTime<Utc>,
}

impl TxOutput for Cancelled {}

/// 送る本文 (`tenko_cancelled`。測定の口の点呼の節目と同じ形)
pub fn payload(tenant_id: Uuid, c: &Cancelled) -> Value {
    json!({
        "event": TENKO_CANCELLED,
        "timestamp": c.completed_at,
        "tenant_id": tenant_id,
        "data": {
            "session_id": c.id,
            "employee_id": c.employee_id,
            "employee_name": c.employee_name.clone().unwrap_or_default(),
            "tenko_type": c.tenko_type,
            "responsible_manager_name": c.responsible_manager_name,
            "cancel_reason": CANCEL_REASON,
        }
    })
}

/// 止まった点呼を持つテナント
pub async fn tenants(pg: &mut PgClient) -> Result<Vec<Uuid>, Error> {
    pg.tenant_tx(Uuid::nil(), |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(sql::LIST_TENANTS, &[(&STALE_MINUTES, Type::INT4)])
                .await?;
            Ok(rows.iter().map(|r| r.get::<_, Uuid>(0)).collect())
        })
    })
    .await
}

/// テナントの止まった点呼を取消にする (本番の行 → dev の行、1 つの transaction)。返すのは (取消にした本番の行, dev の行の数)
pub async fn cancel(pg: &mut PgClient, tenant_id: Uuid) -> Result<(Vec<Cancelled>, u64), Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let params: [(&(dyn tokio_postgres::types::ToSql + Sync), Type); 3] = [
                (&tenant_id, Type::UUID),
                (&STALE_MINUTES, Type::INT4),
                (&CANCEL_REASON, Type::TEXT),
            ];
            let live = tx
                .query_typed(sql::CANCEL, &params)
                .await?
                .iter()
                .map(|r| Cancelled {
                    id: r.get(0),
                    employee_id: r.get(1),
                    tenko_type: r.get(2),
                    responsible_manager_name: r.get(3),
                    employee_name: r.get(4),
                    completed_at: r.get(5),
                })
                .collect();
            set_device_dev(tx, true).await?;
            let dev = tx.query_typed(sql::CANCEL, &params).await?.len() as u64;
            Ok((live, dev))
        })
    })
    .await
}

/// 1 回の取消 (Cron から毎時 0 分、予定超過の確認の後)。取消にした本番のセッションごとに `tenko_cancelled` をメールと
/// webhook で送る。DB の失敗は固定の語でログに出し、次へ進む。返すのは取消にした数の合計 (dev の行も数える)
pub async fn run(
    pg: Arc<Mutex<PgClient>>,
    sender: Sender,
    mailer: Option<SharedMailer>,
    log: LogSink,
) -> u64 {
    let list = {
        let mut c = pg.lock().await;
        tenants(&mut c).await
    };
    let list = match list {
        Ok(l) => l,
        Err(e) => {
            log(&format!("tenko: stale tenants failed: db ({})", kind(&e)));
            return 0;
        }
    };
    let mut total = 0;
    for tenant_id in list {
        let done = {
            let mut c = pg.lock().await;
            cancel(&mut c, tenant_id).await
        };
        let (live, dev) = match done {
            Ok(d) => d,
            Err(e) => {
                log(&format!("tenko: stale cancel failed: db ({})", kind(&e)));
                continue;
            }
        };
        total += live.len() as u64 + dev;
        let events: Vec<Event> = live
            .iter()
            .map(|c| Event::new(TENKO_CANCELLED, payload(tenant_id, c)))
            .collect();
        // メールを先に (webhook は再送の待ちで長くかかりうる。予定超過の確認と同じ)
        notify(&pg, mailer.as_ref(), &log, tenant_id, &events).await;
        for event in events {
            deliver(&pg, &sender, &log, tenant_id, event).await;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_has_cancel_reason() {
        let c = Cancelled {
            id: Uuid::max(),
            employee_id: Uuid::nil(),
            tenko_type: "pre_operation".into(),
            responsible_manager_name: None,
            employee_name: None,
            completed_at: DateTime::from_timestamp_millis(0).unwrap(),
        };
        let p = payload(Uuid::nil(), &c);
        assert_eq!(p["event"], "tenko_cancelled");
        assert_eq!(p["timestamp"], "1970-01-01T00:00:00Z");
        assert_eq!(p["data"]["session_id"], json!(Uuid::max()));
        assert_eq!(p["data"]["employee_name"], "");
        assert_eq!(p["data"]["responsible_manager_name"], Value::Null);
        assert_eq!(p["data"]["cancel_reason"], CANCEL_REASON);
        assert!(p.get("mail").is_none());
    }
}
