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
//! 本番の行 → dev の行 ([`crate::set_device_dev`]) の 2 文で取消す。メールも webhook も送らない。ログは固定の語と件数だけ。
//! 1 つのテナントで DB が失敗しても、ログを出して次のテナントへ進む。

use std::sync::Arc;

use alc_worker_db::{kind, PgClient};
use futures_util::lock::Mutex;
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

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
    pub const CANCEL: &str = "UPDATE alc_api.tenko_sessions s \
         SET status = 'cancelled', cancel_reason = $3, completed_at = NOW(), updated_at = NOW() \
         WHERE s.tenant_id = $1 \
           AND s.status NOT IN ('completed', 'cancelled', 'interrupted', 'judgment_pending') \
           AND s.updated_at < NOW() - make_interval(mins => $2) \
           AND NOT EXISTS (SELECT 1 FROM alc_api.tenko_schedules sc \
               WHERE sc.tenant_id = s.tenant_id AND sc.consumed_by_session_id = s.id \
                 AND sc.overdue_notified_at IS NULL AND sc.overdue_notify)";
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

/// テナントの止まった点呼を取消にする (本番の行 → dev の行、1 つの transaction)。返すのは取消にした数
pub async fn cancel(pg: &mut PgClient, tenant_id: Uuid) -> Result<u64, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let params: [(&(dyn tokio_postgres::types::ToSql + Sync), Type); 3] = [
                (&tenant_id, Type::UUID),
                (&STALE_MINUTES, Type::INT4),
                (&CANCEL_REASON, Type::TEXT),
            ];
            let live = tx.execute_typed(sql::CANCEL, &params).await?;
            set_device_dev(tx, true).await?;
            let dev = tx.execute_typed(sql::CANCEL, &params).await?;
            Ok(live + dev)
        })
    })
    .await
}

/// 1 回の取消 (Cron から毎時 0 分、予定超過の確認の後)。DB の失敗は固定の語でログに出し、次へ進む。
/// 返すのは取消にした数の合計
pub async fn run(pg: Arc<Mutex<PgClient>>, log: LogSink) -> u64 {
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
        match done {
            Ok(n) => total += n,
            Err(e) => log(&format!("tenko: stale cancel failed: db ({})", kind(&e))),
        }
    }
    total
}
