# alc-tenko-worker

点呼 (tenko) の Worker `alc-tenko` (Refs ippoan/rust-alc-api#680)。rust-alc-api の `crates/alc-tenko` を移す先で、
path・method・JSON の形・status は rust と同じ (alc-app の管理画面・キオスク・点呼の電話のアプリがそのまま使う)。
直下 = Worker (wasm 専用)、`crates/tenko/` = 口・SQL。W7 は 4 段 (オーナーの決定): W7-0 使われていない口の整理 /
W7a 読み取りと管理 / W7b webhook の送信 (点呼のセッションは alc-measurements-worker へ移した) /
**W7c 予定超過の確認を Cron Trigger (毎時 0 分) へ (通知済みの印を先に付けた行だけ送る)**。点呼の記録の入口は worker 移行の後に
測定の口 (alc-measurements-worker) へ一本化する (オーナーの決定。段の口はそれまでのつなぎ)。
構造は `.claude/skills/alc-tenko-worker-map`、口の一覧は README。auth-worker の振り分け (`ALC_BINDING_ROUTES`) は別の PR。

## コマンド
```bash
bash scripts/check-exposure.sh && bash scripts/check-exposure-test.sh
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown --release -- -D warnings
bash scripts/fetch-migrations.sh   # 版は scripts/ALC_MIGRATIONS_REV
TENKO_TEST_ADMIN_DATABASE_URL=postgresql://postgres:<pw>@127.0.0.1:<port>/postgres cargo test --workspace
worker-build --release && npx wrangler@4.144.0 deploy --dry-run
```
DB テストは使い捨ての postgres:17 へ (ほかの worker のテストと同じ DB を使い回さない。準備は 1 回きりで冪等でない)。
URL が無ければ失敗 (skip しない)。接続ロールは `alc_api_rt`。

## 規範
- 公開範囲を弱めない: 本番・staging とも Service Binding だけ (どの env も `workers_dev`/`preview_urls` = false、route 無し)。
  Hyperdrive (`TENKO_HYPERDRIVE`) は本番だけ。`wrangler.toml` の表の順を変えない (新しい表は placement より後)。
- **ログ・エラー応答は固定の語だけ。** エラーの文 (`{e}`)・tenant_id・社員の名前・電話番号を出さない。
  DB の失敗は `tenko: <段> failed: db (<kind>)`。応答の本文は rust と同じ (多くの失敗は status だけ、点呼の電話の登録は文言つき)。
- **dev の軸:** `tenko_records`・`tenko_schedules`・`equipment_failures`・`webhook_deliveries`・`tenko_sessions` を読み書きする
  transaction は最初に `set_device_dev` (`X-Device-Dev: 1` のとき `app.device_dev` を立てる)。健康の基準値・webhook の設定・
  点呼の電話の表は dev の軸を持たない。
- **点呼の電話のアプリの口** (`/tenko-call/register`・`/tenko-call/tenko`) はテナントのヘッダーを見ない。テナントの決まる前の文は
  SELECT が USING (true) の番号・乗務員の表を読む文だけで、nil のテナントの transaction で流す。書き込みは引いたテナントで。
- SQL に tenant_id を明示する (rust は RLS 任せの文があった)。絞り込みは文を組み立てず `($n IS NULL OR ...)` の 1 文。
- 乗務員情報の任意の項目 (労働時間・指導・携行品・記録・点検・故障・整備) は項目ごとに別の transaction で読み、失敗は空の配列 (rust と同じ)。
- 健康の基準値の血圧の有効時間 `bp_validity_minutes` (alc-migrations 222。rust に無い): NULL = 当日中 (日本時間)、数 = 分。体温の
  `measurement_validity_minutes` とは別。作成で省略 = NULL。更新は来ていなければそのまま・`null` で当日中へ戻す・数で分 (ほかの欄の
  「null は変えない」と違う)。0 以下は 400 `invalid_bp_validity`。使う側 (2 回までの数え・点呼に写す血圧) は alc-measurements-worker。
- 予定超過の分数: 予定超過の確認 (`overdue.rs`) はテナントの `tenko_settings.overdue_minutes` (行が無ければ 60。`GET`・`PUT /tenko/settings`)。ダッシュボードの超過の一覧も同じ規則 (`overdue::sql::IS_OVERDUE` を共有)。
- **予定ごとの「予定超過を通知する」印** (`tenko_schedules.overdue_notify`、alc-migrations 266。Refs ippoan/alc-app#676): false の予定は
  予定超過の通知にも期限超過の一覧にも入らない (`IS_OVERDUE` の先頭)。作成で省けば true、更新で省けば今のまま。**印だけの更新は消費済みでも通す**
  (ほかの欄を含む更新は今までどおり未消費だけ)。止まった点呼の自動取消は、印が false の予定なら通知を待たない。業務後の予定の初期値の企業設定は
  `tenko_settings.post_operation_overdue_notify` (NULL = true)・`post_operation_offset_minutes` (NULL = 480、1〜1440)。GET は列のまま (null = 既定)、
  PUT は 送らない = そのまま・null = NULL・値 = その値。
- 遠隔点呼で始める業務前の指示事項 (alc-migrations 300、Refs ippoan/alc-app#1317): 全員に共通の文は `tenko_settings.remote_instruction`
  (`GET`・`PUT /tenko/settings`)、乗務員ごとの文は `tenko_employee_instructions` (`employee_instructions.rs`)。登録・変更・削除は同じ transaction で `tenko_instruction_history`
  (301。`instruction_history.rs`。操作した人は氏名の写し) に残す。ここは登録だけで、点呼へ写す・既定の文・
  「1 回だけ」を使い終わりにするのは alc-measurements-worker。
- wasm32 で chrono の `Utc::now()` を使わない (時計は `AppState.clock`。Workers は `Date.now()`)。
- DB は `PgClient::tenant_tx` + `query_typed` 系だけ。名前付き prepared statement 禁止。Row を tx の外へ出さない。
- **点呼のセッション** (`/api/tenko/sessions*`) は持たない: 点呼の記録の入口の一本化で ippoan/alc-measurements-worker へ移した
  (点呼セッション・点呼記録を書く worker はあちらだけ。Refs ippoan/rust-alc-api#680)。ここに足し直さない。
- **webhook の送信** (`deliver.rs`): 口 (`fire.rs`・`overdue.rs`) は送らずに `AppState.outbox` に積み、worker (`src/lib.rs`) が応答の後に `ctx.wait_until` で送る。
  fire-and-forget の spawn はしない。**dev端末の要求では積まない** (rust の `spawn_webhook` と同じ)。署名・再送 (1 秒・5 秒、3 回まで)・
  配信の記録は rust と同じ。外向きの HTTP (`src/webhook.rs`) はリダイレクトを追わず 7 秒で打ち切る (rust は 10 秒。
  3 回 × 7 秒 + 待ち 1 秒 + 5 秒 = 最長 27 秒で、`wait_until` の上限 = 応答の後 30 秒に収める)。
- **webhook を預かる口** (`fire.rs`、`POST /internal/webhooks/fire`): 点呼の段を進める測定の口 (alc-measurements-worker) が
  Service Binding で渡す。**`/api` の外に置く** (auth-worker は `/api/...` しか渡さないので外から届かない。振り分けの表にも載せない)。
  種類は `EVENT_TYPES` の 12、payload の `tenant_id` はヘッダーのテナントと一致 (でなければ 400)、dev端末の要求は積まない。
  積んだ控え (`outbox`) を応答の後の `deliver_all` で送る。payload の一番外の `mail` が false の控えはメールだけ送らず
  (`mail::mail_wanted`。同じ出来事のメールを 1 通にする)、webhook の本文からはその鍵を外す。
- **予定超過の確認** (`overdue.rs`、W7c): `src/lib.rs` の `scheduled` (wrangler.toml の `[triggers]` = 毎時 0 分、**本番だけ**。triggers は env に
  継承されるので env.staging / env.local は `crons = []`、check-exposure.sh が検査) から `overdue::run`。未通知の超過した予定を持つテナントを
  SECURITY DEFINER の関数で引き、**通知済みの印を先に付ける UPDATE** (`sql::CLAIM`) が返した予定だけを `deliver` で送る (2 つの実行が
  重なっても 1 回だけ。rust は読む → 印 → 送るで重なると 2 回送りえた)。超過 = 時刻 + テナントの分数 を過ぎても点呼が完了していない (未消費、または消費したセッションが completed・cancelled 以外で「中断で終了」(`interrupt_closed_at`) もしていない。中断で終了した点呼は終わっているので超過にも通知にも入らない)。分数は CLAIM の中で引く。dev の軸は立てない。
- **点呼のメールの宛先は種類で 4 つのグループ** (`mail::route`・`mail::GROUPS`、Refs ippoan/alc-app#676・#1088): IT点呼・遠隔点呼 の着信と判定
  (`mail::NOTICE_KINDS`) と毎朝の判定待ちのまとめは **「IT点呼通知」** (件名「【IT点呼通知】」。テナントには空で始まり、宛先を入れるまで
  誰にも届かない)、点呼の完了 (`tenko_completed`) は「通常点呼通知」、機器故障 (`equipment_failure`) は「機器故障」、
  ほか (取消・安全運転の判定の不合格を含む) は「点呼の異常」。どれもグループが無いテナントには送らない。
- **点呼の異常のメール** (`mail.rs`、Refs ippoan/alc-app#676): 中断・日常点検の NG (fire の控え。worker が応答の後に `notify_all`) と
  遅延 (`overdue::run` が CLAIM で印を付けた予定だけ) を、notify のグループ「点呼の異常」の宛先へ 1 人 1 通。送り手は `send_email` の
  binding `ANOMALY_EMAIL` (destination_address 無し) と変数 `NOTIFY_EMAIL_FROM` (`src/mail.rs`)。遅延のテナントは
  `list_tenko_overdue_tenants()` (migration 212。webhook の設定の有無を見ない) で引く。ログは固定の語だけ。
- **IT点呼・遠隔点呼 の判定待ちと判定のメール** (Refs ippoan/alc-app-s3#352・ippoan/alc-app#676。宛先はグループ「IT点呼通知」):
  - 毎朝のまとめ (`it_pending.rs`): `[triggers]` の `"0 21 * * *"` (= 06:00 日本時間。`scheduled` が `it_pending::CRON` で分ける)。判定待ち =
    判定が空で、点呼方法 `IT点呼` (取消のほかは status を問わない。管理画面の判定待ちの一覧と同じ。`cancelled` は中止 = `ABORT_CANCEL_REASONS` だけ載せる) か `遠隔点呼` の `judgment_pending`・dev の行を除く。
    各行に点呼の方法。テナントは `list_it_tenko_pending_tenants()` (migration 217、264 で遠隔点呼を足した) で引き、0 件のテナントには送らない。送った印は付けない (1 日 1 回の cron に任せる)。
  - 着信 (`mail.rs` の `it_tenko_pending`・`remote_tenko_pending`): 測定の口が判定待ちの IT点呼・遠隔点呼 ができたときに `fire` へ渡す。
    判定 (`tenko_judged`): IT点呼・遠隔点呼 の運行管理者の判定 (OK でも NG でも、可否・理由・代替措置まで)。3 つとも**メールだけ**
    (`mail::MAIL_ONLY`。webhook の設定の種類に無いので `deliver_all` は飛ばす)。
- **遠隔点呼への切り替えのメール** (`mail.rs` の `tenko_escalated`。認定要件 11「安全な運転ができないおそれ → 直ちに運行管理者へ通知」):
  測定の口が血圧・体温の平時の値の許容幅外れで遠隔点呼へ切り替えたときに `fire` へ渡す。**メールだけ** (`mail::MAIL_ONLY`)、
  宛先はグループ「点呼の異常」。測った値・平時の値は在る項目だけ載せる。
- **止まった点呼の自動取消** (`stale.rs`、Refs ippoan/alc-app#676): 毎時の `scheduled` で **`overdue::run` の後に** `stale::run`。最後の動き
  (`updated_at`) から 60 分 (`STALE_MINUTES`) を過ぎ、status が completed・cancelled・interrupted・judgment_pending 以外で、消費した予定が
  無いか予定超過の通知済みのセッションを `cancelled` (`cancel_reason` = 放置のため取消、`completed_at`) にする。テナントは
  `list_tenko_stale_tenants(int)` (migration 264) で引き、テナントごとの 1 つの transaction で本番の行 → dev の行の 2 文。
  取消した本番のセッションごとに `tenko_cancelled` をメール (グループ「点呼の異常」) と webhook で送る (dev の行は送らない)。
- **機器故障の記録** (`failures.rs`): 管理画面の `POST /tenko/equipment-failures` は記録の後に `equipment_failure` を控えに積み、
  worker が応答の後に webhook とグループ「機器故障」へのメールで送る (dev端末の要求では積まない)。
- **ダッシュボードの中断**: `interrupted_sessions` は「中断で終了」(`interrupt_closed_at`、migration 262) していないものだけ、
  `interrupt_closed_today` は今日「中断で終了」した数 (alc-app の画面が読む欄名。変えない)。
- **点呼の事業者・受委託** (`companies.rs`・`consignments.rs`、`/api/tenko/companies`・`/api/tenko/consignments`、admin だけ。alc-migrations 214。Refs ippoan/alc-app#676):
  事業者は営業所 (`tenko_offices.company_id`) の振り分けと `is_self` (1 テナント 1 行。付け替えは同じ transaction) を持つ。受委託は
  委託 → 受託の営業所の組で、2 つの事業者が付いていて別であること・到達番号の形・期間 (両方か両方空、5 年未満) を worker が検める。
  点呼の判定 (alc-measurements-worker) はまだこの表を読まない。**点呼の届出の書き込む値 (`filing-settings`) は `?company_id=` 必須** (表は
  `tenko_company_filing_settings`、旧 `tenko_filing_settings` は読まない)。申請済みの控えは `company_ids` 付きで返し、
  `PUT /tenko/filing-archives/{到達番号}/companies` で振り分ける (R2 の list の後に別の短い `tenant_tx` で読む)。
- **点呼の届出の申請済みの控えの保管** (`filing_archives.rs`、`/api/tenko/filing-archives*`、admin だけ): e-Gov の申請済みの控え (zip) を
  **到達番号で** R2 (binding `TENKO_FILINGS_R2`。本番と staging で別の bucket、env.local は持たない = その 3 口だけ 503) に置く。
  e-Gov の API v2 は申請書・添付を返さず、控えは提出直後に一度しか出ないため。DB に行を持たない (名前・要約・保存した人・時刻は
  customMetadata)。キーは `{tenant_id}/{到達番号}.zip` (同じ到達番号は上書き)。
  置き場の trait (`FileStore`) は crate、R2 の実装は `src/r2.rs` (wasm 専用)。R2 の future は Send でないので `tenant_tx` の中で await しない。
- **点呼の届出の申請の下書き** (`filings.rs`、`/api/tenko/filings*`、admin だけ、migration 215): 営業所は `tenko_offices` の写し、
  PATCH (到達番号を付ける) は同じ transaction で `tenko_filing_archive_companies` に追記 (ON CONFLICT DO NOTHING)、下書き (到達番号なし) だけ消せる。
- **IT点呼の席の運行管理者の交代の記録** (`seat_managers.rs`、`/api/tenko/seat-manager-changes`、alc-migrations 247。追記だけの表):
  POST は**運行管理者席の鍵だけ** (席 = auth-worker が付ける `X-Device-Id`。直前と同じ人なら書かない)、GET は **admin だけ**
  (営業所は読む時点の `tenko_office_devices` で引く)。dev端末の席の行は `dev = true` で残す (dev の軸の RLS は持たない)。
- **携帯への電話の着信履歴** (`phone_calls.rs`、`/api/tenko/phone-calls`・`/api/tenko/phone-call-phones`、alc-migrations 275): どの口も**運行管理者席の鍵と admin だけ**。
  例外は自動の書き込み 2 つ (`PUT /{id}` と、`relink` でない `history`) で、ESP32 をつないだキオスクの鍵にも開ける (`record_guard`。一覧・書き直し・削除は開けない)。
  自動の行 (`PUT`) は id を画面が決め、空いている欄だけを埋める (一度入った値と、人が書いた名前・メモは変えない)。`PATCH` は自動の行では名前とメモだけ。
  **番号は個人情報なので、消すときは値ごと消す** (`DELETE`。どの携帯にいつ、だけを印付きで残す)。携帯の履歴の読み直し (`history`) や送り直しで戻さない。
  **かけてきた社員** (`employee_id`、alc-migrations 276) は、番号が新しく入った書き込みの後に `link` が引く: Service Binding `ALC_LINEWORKS` の
  by-phone (番号 → LINE WORKS の userId) → `bp_notify_settings` → 社員。社員の番号をこの DB に写さない。引けなくても記録は失敗にしない。結び付きを変えた直後 (10 分) は、
  着信が増えない履歴の取得でも引き直す。
  **番号が LINE WORKS に在ったか** (`lineworks_match`、alc-migrations 281): 引くたびに、引いた番号の着信の全部に `none`・`one`・`many` (2 人以上が同じ番号) を残す。userId は残さない。
  引けなかった回・`shared` の無い古い応答で分からない番号は変えない。番号の書き直し・削除で NULL に戻す。
  **名前の付かない着信の知らせ** (`name_notified_at`、alc-migrations 277): 番号が在るのに社員と結び付かなかった着信 (LINE WORKS に無い番号も) を、`notify_unlinked` が
  notify のグループ「着信の名前なし」の人へ LINE WORKS で知らせる (同じ `ALC_LINEWORKS` の messages)。**着信 1 件につき 1 回。同じ番号でも着信のたび** (先に印 → 送信 → 全員に
  失敗したら印を外す)。足してから 7 日以内だけ。1 通に 20 件まで (超えた分は「ほか N 件」。印は付く)。グループ・宛先が無ければ印も付けない。人が名前を書いた番号・電話帳に在る番号・番号の無い着信・dev の行は知らせない。宛先の id は repo に書かない。
  **未登録の番号の着信のまとめ** (`phone_digest.rs`): `[triggers]` の `"0 22 * * *"` (= 07:00 日本時間) に、前の平日の 0 時から今日の 0 時までの未登録の着信
  (点呼受付の「未登録」と同じ条件) を、同じグループの人へ番号ごとに 1 行の 1 通で送る。土日祝 (`jp_holiday.rs`、年末年始は平日) は送らず、次の平日にまとめる。
  着信のたびの知らせとは別 (印を見ない・付けない)。送り直さない。テナントは RLS の無い `tenants` の全部。
  **点呼簿の振り分けの知らせ** (`sheet_runs.rs`): `[triggers]` の `"0 4 * * *"` (= 13:00 日本時間) に、過去 3 日 (土日祝をはさめば前の平日まで、5 日まで) の、
  まだ振り分けていない日 (その日が終わってからの実行が無い) と「要確認」の残る日を、notify のグループ「点呼簿の振り分け」の人へ 1 通で送る。営業所ごとに分け、日曜・祝日は送らない (土曜は送る)。一度でも実行した営業所は、何日止まっていても載せる。どの営業所の記録も無い日は、印の無い電話が在ればその件数で知らせる (記録が無いことを理由に黙らない)。
  社員を消さない版 (v0.1.42 以前) へ戻すと、紐づいた着信の削除が 276 の CHECK で 500 になる。
  **着信から LINE WORKS の人と社員を結び付ける** (`phone_call_link.rs`、`/{id}/lineworks-owner`・`/{id}/link`): `bp_notify_settings.lineworks_user_id` は血圧の結果の宛先と
  auth-worker の権限の判定に使われるので、**条件を緩めない**: 席の鍵は、席に今の運行管理者が居て (`seat_managers` の `LATEST`・`IS_MANAGER`)、社員の role が空か driver だけのとき。admin のログインは役割を問わない。
  dev端末は断る。持ち主はサーバーが引き直す (画面から userId を受けない・返さない)。確かめる・書く・`bp_notify_link_changes` (alc-migrations 282) への記録は 1 つの transaction で、社員の行を lock してから。
  **電話帳** (`phone_book.rs`、`/api/tenko/phone-calls/phone-book`、alc-migrations 278): 番号の揃え方は SQL の式 1 つ (`dial!`) だけ (Rust に写さない)。
  着信には写さず、一覧で結び付ける (`book_name`)。dev の軸は持たない。点呼の印 `tenko_kinds` (pre・mid・post) は PATCH だけが書き、送らなければ今のまま。
  **営業所の略称** (`office_short_names.rs`、`/api/tenko/office-short-names`、alc-migrations 279): 一番星の部門C (社員の `department_code`) に付ける。
  鍵は点呼の営業所との対応 (231) と同じ (source, code)。着信には写さず、一覧で結び付ける (`employee_office`)。部門の名前では結び付けない。
  **運行管理者の略称** (`manager_short_names.rs`、`/api/tenko/manager-short-names`、alc-migrations 287。Refs ippoan/alc-app#1196): 点呼簿 (Excel) の点呼者に入れる。
  口は同じ `guard` (GET も社員の名前を返すので外さない)。対象は在籍 (消されておらず `retire_date` が空) で `role` に manager を含む社員だけで、ほかの社員には付けも消しもできない (400 `invalid_employee`)。
  **運行管理者の勤務割** (`manager_roster.rs`、`/api/tenko/manager-shifts`・`/api/tenko/manager-shift-groups`・`/api/tenko/manager-roster`、alc-migrations 288・290・291。Refs ippoan/alc-app#1196): 点呼の営業所ごとのシフト
  (名前・始まり・終わり。終わり ≦ 始まりは翌日まで) と、日 × シフトに運行管理者 1 人。口は同じ `guard` (席の PC で編集する)。シフトの削除は論理削除で、勤務割は残す
  (読むときは期間の勤務割が指す消したシフトも `deleted: true` で返す)。入れられる人は略称と同じ条件 (`is_manager!` を共用。admin は足さない)。書き込みは日 (62 まで) × 組 (20 まで) を 1 つの transaction で。
  シフトは営業所ごとの**グループ** (`manager_shift_groups`、290。「平日」「土日」など) に入れられる (`group_id`、null = グループなし)。グループの削除は論理削除で、
  その今のシフトも同じ transaction で消す。**日のグループは `manager_duty_days` (291。1 営業所 1 日 1 グループ) に覚え、行の無い日 = グループ未定**
  (勤務割の行から推定しない。グループを消しても日の行は残り、GET の `groups` に `deleted: true` で出る)。新しい口は作らず、勤務割の PUT で:
  `group_id` が uuid = 日のグループを upsert し、その日のほかのグループの行を消してから入れる・null = 日の行とグループの付いたシフトの行を消す
  (どちらも `entries` は 0 件でよい)・**送らない** = entries のシフトが各日のグループと合うか (グループなしのシフトは未定の日だけ) を検め、合わなければ
  全体を 400 `invalid_day_group` (外す null も同じ)。GET は `days: [{date, group_id}]` (行のある日だけ)。
  **電話の時の位置** (一覧の `position`・`/{id}/positions`): `dtakologs` を読むだけで、着信に残さない (7 日以内だけ)。乗務員名の頭の `(社員番号)` で引く。
  `data_date_time` は TEXT なので、索引が効くよう **`::timestamptz` で列を包まず**同じ形の文字列で比べる (文を変えたら `alc_api_rt` の `EXPLAIN` で
  Index Cond に上限と下限が出るのを確かめる)。一覧で引けなくても一覧は返す。
- **検知器の測定の印** (`measurement_marks.rs`、`/api/tenko/measurement-marks`・`/lookup`、alc-migrations 280): どの口も**運行管理者席の鍵と admin だけ**。測定そのものは持たず、
  人が付けた始業・中間・終業だけを残す (自動では付けない)。**旧検知機のアルコールの値を受けない・残さない** (本文の知らない欄は 400、`ref` は社員番号と時刻だけ)。着信の表には混ぜない。
  dev の軸の RLS は持たず、`dev` の列で分ける (dev端末は本番の印を変えられない)。車両は `dtakologs` からその日の一番近い 1 行を SQL の中で選び、残さない。乗務員の当て方
  (`driver_matches!`)・日数・時刻の形は `phone_calls.rs` と共用。
- `coverage_100.toml` の登録を外さない。CI の本数 (lib 40・admin_db 4・call_db 2・companies_db 3・consignments_db 2・deliver_db 2・employee_instructions_db 5・failures_db 1・filing_db 4・filings_db 2・filing_archives_db 6・fire_db 2・it_pending_db 3・mail_db 6・manager_roster_db 9・manager_short_names_db 3・measurement_marks_db 5・office_short_names_db 3・offices_db 7・overdue_db 5・phone_book_db 8・phone_calls_db 36・records_db 10・schedules_db 9・seat_managers_db 3・stale_db 4・views_db 3)
  はテストを足したら上げる。
- public repo: ホスト名・tenant UUID・個人情報を書かない。`v*` タグ = 本番 (Tag Release 手動)。
- kit の rev は直下 `Cargo.toml` の 1 か所 (alc-devices-worker と同じ rev)。
