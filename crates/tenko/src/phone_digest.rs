//! 未登録の番号の着信の、平日の朝のまとめ (Refs ippoan/alc-app#1174)。
//!
//! 平日 (土日と祝日を除く) の朝 7 時 (日本時間。worker の Cron Trigger [`CRON`]、本番だけ) に、前の平日の 0 時から今日の 0 時までの
//! 未登録の着信を、番号ごとに 1 行の 1 通にして、notify のグループ「着信の名前なし」([`crate::phone_calls::NOTICE_GROUP`]) の人へ
//! LINE WORKS で送る。火〜金は前日の分、休みの後は休みの間の分と、その前の平日の分になる。
//!
//! - 未登録 = 点呼受付の着信履歴の「未登録」と同じ (番号が在り、社員でも電話帳でもない)。dev の行・消した行・画面で除外した行 (点呼の印 `skip`) は除く
//! - 着信のたびの知らせ ([`crate::phone_calls`]) とは別に送る。そちらで知らせた着信も載せ、印 (`name_notified_at`) は見ず、付けない
//! - 0 件・宛先の無いテナントには送らない。送れなくても送り直さない (ログだけ)

use alc_worker_db::{PgClient, TxOutput};
use chrono::{DateTime, Days, NaiveDate, NaiveTime, TimeDelta, Utc};
use tokio_postgres::types::Type;
use tokio_postgres::Error;
use uuid::Uuid;

use crate::jp_holiday::is_weekday;
use crate::phone_calls::{
    in_jst, notice_recipients, now, send_to_all, text_of, Unnamed, NOTICE_GROUP,
};
use crate::AppState;

/// 22:00 UTC = 07:00 日本時間 (wrangler.toml の `[triggers]`)。worker の `scheduled` はこの式で分ける
pub const CRON: &str = "0 22 * * *";

pub mod sql {
    use crate::phone_book::dial;

    /// 会社の全部 (tenants は RLS の無い表)
    pub const TENANTS: &str = "SELECT id FROM alc_api.tenants ORDER BY id";
    /// $2 以上・$3 未満の未登録の着信を、番号ごとに 1 行 (時刻・携帯・LINE WORKS に在ったかは最後の着信のもの)
    pub const UNREGISTERED: &str = concat!(
        "SELECT (array_agg(c.id ORDER BY c.started_at DESC, c.id))[1], c.caller_number, max(c.started_at), \
           (array_agg(p.name ORDER BY c.started_at DESC, c.id))[1], \
           (array_agg(c.lineworks_match ORDER BY c.started_at DESC, c.id))[1], count(*) \
         FROM alc_api.phone_calls c \
         LEFT JOIN alc_api.phone_call_phones p ON p.tenant_id = c.tenant_id AND p.phone_mac = c.phone_mac \
         WHERE c.tenant_id = $1 AND c.started_at >= $2 AND c.started_at < $3 \
           AND c.deleted_at IS NULL AND NOT c.dev AND NOT 'skip' = ANY(c.tenko_kinds) \
           AND c.caller_number IS NOT NULL AND c.employee_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM alc_api.phone_book b WHERE b.tenant_id = c.tenant_id AND b.number = ",
        dial!("c.caller_number"),
        ") GROUP BY c.caller_number"
    );
}

pub(crate) struct Tenant(pub(crate) Uuid);

impl TxOutput for Tenant {}

pub(crate) async fn tenants(pg: &mut PgClient) -> Result<Vec<Tenant>, Error> {
    pg.tenant_tx(Uuid::nil(), |tx| {
        Box::pin(async move {
            let rows = tx.query_typed(sql::TENANTS, &[]).await?;
            Ok(rows.iter().map(|r| Tenant(r.get(0))).collect())
        })
    })
    .await
}

async fn unregistered(
    pg: &mut PgClient,
    tenant_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Unnamed>, Error> {
    pg.tenant_tx(tenant_id, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query_typed(
                    sql::UNREGISTERED,
                    &[
                        (&tenant_id, Type::UUID),
                        (&from, Type::TIMESTAMPTZ),
                        (&to, Type::TIMESTAMPTZ),
                    ],
                )
                .await?;
            Ok(rows.iter().map(Unnamed::read).collect())
        })
    })
    .await
}

/// `today` の朝に送る最初の日 (前の平日)。`today` が土日祝なら None (送らない)
pub fn first_day(today: NaiveDate) -> Option<NaiveDate> {
    let mut day = today - Days::new(1);
    while !is_weekday(day) {
        day = day - Days::new(1);
    }
    is_weekday(today).then_some(day)
}

/// 日本時間の `day` の 0 時
pub(crate) fn midnight(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(NaiveTime::MIN).and_utc() - TimeDelta::hours(9)
}

/// 見出し (`12/18〜12/20`。1 日だけなら `12/21`)
fn heading(first: NaiveDate, today: NaiveDate) -> String {
    let last = today - Days::new(1);
    let mut days = first.format("%m/%d").to_string();
    if first != last {
        days.push_str(&last.format("〜%m/%d").to_string());
    }
    format!("【未登録の番号の着信】{days}")
}

/// 1 回のまとめ (Cron から毎朝)。返すのは、1 人以上に届いたテナントの数。1 つのテナントで失敗しても次へ進む
pub async fn run(state: &AppState) -> usize {
    let today = in_jst(now(state)).date_naive();
    let Some(first) = first_day(today) else {
        return 0;
    };
    let list = tenants(&mut *state.pg.lock().await).await;
    let list = list.unwrap_or_else(|e| {
        state.db_fail("phone digest tenants", &e);
        Vec::new()
    });
    let mut sent = 0;
    for Tenant(tenant_id) in list {
        match send(state, tenant_id, first, today).await {
            Ok(done) => sent += usize::from(done),
            Err(e) => {
                state.db_fail("phone digest", &e);
            }
        }
    }
    sent
}

/// 送る間は DB の lock も transaction も持たない
async fn send(
    state: &AppState,
    tenant_id: Uuid,
    first: NaiveDate,
    today: NaiveDate,
) -> Result<bool, Error> {
    let to = notice_recipients(&mut *state.pg.lock().await, tenant_id, NOTICE_GROUP).await?;
    if to.is_empty() {
        return Ok(false);
    }
    let (from, until) = (midnight(first), midnight(today));
    let calls = unregistered(&mut *state.pg.lock().await, tenant_id, from, until).await?;
    if calls.is_empty() {
        return Ok(false);
    }
    let text = text_of(&heading(first, today), calls);
    Ok(send_to_all(state, tenant_id, to, &text).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_the_days_since_the_last_weekday() {
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        let head = |m, d| first_day(day(m, d)).map(|f| heading(f, day(m, d)));
        let is = |days: &str| Some(format!("【未登録の番号の着信】{days}"));
        assert_eq!(head(12, 22), is("12/21")); // 火 → 月
        assert_eq!(head(12, 21), is("12/18〜12/20")); // 月 → 金土日
        assert_eq!(head(12, 19), None); // 土
        assert_eq!(head(12, 20), None); // 日
        assert_eq!(head(11, 3), None); // 文化の日 (火)
        assert_eq!(head(11, 4), is("11/02〜11/03")); // 祝日の翌日
        assert_eq!(head(9, 24), is("09/18〜09/23")); // 5 連休の翌日
        assert_eq!(
            midnight(day(12, 21)).to_rfc3339(),
            "2026-12-20T15:00:00+00:00"
        );
    }
}
