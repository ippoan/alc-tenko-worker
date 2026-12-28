# alc-tenko-worker

alc の点呼 (tenko) の Cloudflare Worker `alc-tenko`。rust-alc-api (Cloud Run) の `crates/alc-tenko` を移したもの
(W7、Refs ippoan/rust-alc-api#680)。型は ippoan/alc-devices-worker と同じ。呼び手は auth-worker の Service Binding だけ。

W7a は読み取りと管理、W7b は webhook の送信、W7c は予定超過の確認 (点呼のセッション `/api/tenko/sessions*` は
ippoan/alc-measurements-worker へ移した。Refs ippoan/rust-alc-api#680)
(Cron Trigger で毎時 (0 分)・本番だけ。通知済みの印を先に付けた予定だけ `tenko_overdue` の webhook で送る)。

## 口 (path・method・JSON の形・status は rust-alc-api と同じ)

管理画面・キオスク (`X-Tenant-ID` 必須、dev端末の印 `X-Device-Dev: 1` で dev の行を読み書きする):

| path | method | 中身 |
|---|---|---|
| `/api/tenko/records` | GET | 点呼の記録の一覧 (記録の新しい順。乗務員・種類・状態・期間で絞る。`with_instruction=true` で指示事項のある記録だけ) |
| `/api/tenko/records/csv` | GET | 同じ絞り込みの全件の CSV (BOM 付き。判定は点呼のセッションから) |
| `/api/tenko/schedules` | GET・POST | 点呼の予定の一覧・作成 |
| `/api/tenko/schedules/batch` | POST | 予定のまとめての作成 |
| `/api/tenko/schedules/{id}` | GET・PUT・DELETE | 予定の 1 件・更新・削除 (消費済みは 404) |
| `/api/tenko/schedules/pending/{employee_id}` | GET | 乗務員の未消費の予定 (キオスク) |
| `/api/tenko/health-baselines` | GET・POST | 健康の基準値の一覧・作成か上書き |
| `/api/tenko/health-baselines/{employee_id}` | GET・PUT・DELETE | 基準値の 1 件・更新・削除 |
| `/api/tenko/equipment-failures` | GET・POST | 機器故障の一覧・記録 |
| `/api/tenko/equipment-failures/csv` | GET | 機器故障の CSV |
| `/api/tenko/equipment-failures/{id}` | GET・PUT | 1 件・解決の記録 |
| `/api/tenko/equipment-failures/{id}/history` | GET | 変更前の行の履歴 `[{changed_at, old_row}]` (古い順) |
| `/api/tenko/settings` | GET・PUT | 点呼の設定 `{overdue_minutes}` (予定超過の分数 1〜1440。行が無ければ 60・PUT は upsert) |
| `/api/tenko/webhooks` | GET・POST | webhook の設定の一覧・作成か上書き (送信はしない) |
| `/api/tenko/webhooks/{id}` | GET・DELETE | 設定の 1 件・削除 |
| `/api/tenko/webhooks/{id}/deliveries` | GET | 配信の記録 (新しい順に 100 件) |
| `/api/tenko/filing-settings?company_id=<uuid>` | GET・PUT | 点呼の届出・認定申請に差し込む値 (事業者ごとに 1 行、admin だけ。`company_id` が無い・UUID でなければ 400 `company_required`、テナントに無い事業者は 404。行が無ければ既定値・PUT は全欄の置き換え)。213 の欄 (事業者のフリガナ・郵便番号・電話・法人番号・代表者の役職・担当者の部門名と住所、受委託の相手の会社 `partners`) は画面が e-Gov の申請データと突き合わせるのに使う。郵便番号はハイフンを落として 7 桁 (`invalid_postal_code`)、法人番号は 13 桁 (`invalid_corporate_number`)。営業所の要素の `office_id` (任意) は点呼の営業所の id で、名称は省略可・保存時にマスタの名称・住所を写し、応答では今の値に引き直す (消えた営業所は写しのまま。テナントに無い id の PUT は 400 `invalid_office`。無い要素は旧形式で名称必須)。`partners` は書かない (本文の値は読まない): 応答は `office_id` のある営業所のうち事業者が自社以外のものを事業者ごとにまとめる (名称・住所・代表者はその事業者の `operator_*`、名称が無ければ事業者の名称)。`office_id` の要素が無い行は保存済みの値 |
| `/api/tenko/filings` | GET・POST | 点呼の届出の申請の下書き (admin だけ。alc-migrations 215)。GET は `?company_id=` 必須 (無い・UUID でなければ 400 `company_required`) で `created_at` の新しい順。POST 本文 `{company_id, kind: "remote"\|"auto", apply_date: "YYYY-MM-DD", start_date?, offices: [{office_id, role: 1\|2\|3}], created_by_name?}` → 201 で 1 件 `{id, company_id, kind, apply_date, start_date, offices: [{office_id, role, name, address}], arrive_id, created_by, created_by_name, created_at, updated_at}` (営業所はマスタの写し、他社の営業所も可)。`invalid_body`・`company_required`・`invalid_company`・`invalid_kind`・`invalid_date`・`invalid_office` (0 件・役・重複・テナントに無い)・`too_many_offices` (20 件超)・`too_long` |
| `/api/tenko/filings/{id}` | PATCH・DELETE | PATCH 本文 `{arrive_id}` で到達番号を付ける (200 で 1 件。同じトランザクションで控えの振り分けに (到達番号, 申請の事業者) を足す。既存の振り分けは消さない)。形が違えば 400 `invalid_arrive_id`・別の申請に付いていれば 409 `duplicate_arrive_id`。DELETE は下書きだけ (204。到達番号付きは 409 `already_submitted`)。無ければ 404 `not_found` |
| `/api/tenko/filing-archives` | GET | e-Gov で出した点呼の届出の申請済みの控え (zip) の一覧 (R2、admin だけ。`saved_at` の新しい順、1000 件まで)。1 件に `company_ids` (見せる事業者。無ければ `[]`)。R2 の binding が無ければ 503 |
| `/api/tenko/filing-archives/{到達番号}/companies` | PUT | 控えを見せる事業者の置き換え。本文 `{"company_ids": [uuid…]}` → 200 `{id, company_ids}`。R2 に控えが無くても行だけ置ける (置き場が無くても動く)。到達番号の形が違えば 400 `invalid_arrive_id`・本文が読めなければ `invalid_body`・テナントに無い事業者は `invalid_company` |
| `/api/tenko/companies` | GET・POST | 点呼の事業者 (admin だけ)。`[{id, name, is_self, office_ids}]` (名称順)。POST は 201 で 1 件。名称が空 `invalid_name`・500 文字超 `too_long`・同じ名称 `duplicate_name`・テナントの営業所でない id `invalid_office`・id 1000 件超 `too_many_ids`・事業者 100 件超 `too_many_companies` |
| `/api/tenko/companies/{id}` | PUT・DELETE | 事業者の置き換え (`office_ids` は営業所の振り分けの置き換え = 別の事業者から移り、一覧に無い元の営業所は NULL に戻る。`is_self: true` は同じトランザクションでほかの事業者の印を外す)・削除 (204。営業所の振り分けは外れ、書き込む値・控えの振り分けは消える)。無ければ 404 |
| `/api/tenko/consignments` | GET・POST | 事業者間遠隔点呼の受委託 (admin だけ。委託の営業所 → 受託の営業所、`arrive_id`・`permit_no`・`permit_date`・`valid_from`・`valid_to`。`created_at` の順)。POST は 201 で 1 件。営業所がテナントに無い `invalid_office`・事業者が付いていない `office_without_company`・2 つの事業者が同じ `same_company`・到達番号の形 `invalid_arrive_id`・期間が片方だけ/逆順/5 年以上 `invalid_period`・許可番号 100 文字超 `too_long` |
| `/api/tenko/consignments/{id}` | PUT・DELETE | 受委託の全部の置き換え (200)・削除 (204)。無ければ 404 |
| `/api/tenko/filing-archives/{到達番号}` | GET・PUT | PUT は控えを到達番号で保存 (同じ到達番号は上書き)。本文は zip そのまま (先頭が `PK\x03\x04` でなければ 400 `not_zip`)、クエリの `name` (ファイル名を encodeURIComponent。任意・1〜200 文字・無ければ `{到達番号}.zip`) と `meta` (要約の JSON object を encodeURIComponent。任意・4000 文字まで。ヘッダーでは受けない = auth-worker の代理が転送しない) → 200 `{id, name, size, saved_at, saved_by, meta}`。到達番号の形 (16〜18 桁、末尾 1 字だけ英小文字可) でなければ 400 `invalid_arrive_id`・空は 400 `empty`・20 MiB を超えると 413 `too_large`。GET は zip (`Content-Disposition: attachment` で元のファイル名)。無い・形でなければ 404 |
| `/api/tenko/offices` | GET・POST | 点呼の営業所 (運行管理者・車両の所属つき、4 口とも admin だけ。GET だけは運行管理者席の鍵 `X-Device-Role: device-tenko-manager` も読める — 席の遠隔点呼の試験で営業所を選ぶため)。GET は `{offices, vehicles, carins_bases, companies}` (事業者の `{id, name}` の一覧つき — 別の事業者に同じ名称の営業所があるので、画面は事業者名を添えて出す。未削除の車両と、車検証の使用の本拠+使用者の組の一覧つき。組ごとに営業所を選ぶ。組の値は半角・全角の空白を取り除いて正規化。営業所は所属の点呼端末 `device_ids` と事業者 `company_id` (uuid か null) つき)・POST は 201 で営業所 1 件。本文の `company_id` は任意 (null・省略は null)、テナントに無い事業者は 400 `invalid_company` |
| `/api/tenko/offices/{id}` | PUT・DELETE | 営業所の全部の置き換え (`manager_ids`・`vehicle_ids`・`carins_bases`・`device_ids` も。`company_id` も省略すると null に戻る。車両は別の営業所から移る)・削除 (204)。無ければ 404 |
| `/api/tenko/seat-manager-changes` | GET・POST | IT点呼の席の運行管理者の交代の記録 (alc-migrations 247。追記だけ)。POST は運行管理者席の鍵だけ: 本文 `{employee_id, method: "code"\|"card"\|"vein"}`、席は `X-Device-Id`。直前と同じ人なら 200 `{changed: false}`、代われば 201 `{changed: true, id}`。`invalid_body`・`invalid_method`・`invalid_device`・`invalid_manager`。GET は admin だけ: `?office_id=&device_id=&from=&to=&limit=` (RFC 3339、limit 既定 200・上限 1000) → `{changes: [{id, device_id, offices: [{id, name}], employee: {id, name, code}, previous_employee, method, dev, created_at}]}` (新しい順)。`invalid_query`・`invalid_limit`・`invalid_device` |
| `/api/tenko/phone-calls` | GET・POST | 携帯への電話の着信履歴 (alc-migrations 275。運行管理者席の鍵と admin だけ)。GET は `?from=&to=&limit=` → `{calls, phones, dtako_updated_at}` (`dtako_updated_at` はデジタコの位置の記録の一番新しい時刻か null。着信は鳴り始めの新しい順。番号から分かった社員 `employee_id`・`employee_name`・`employee_code`・営業所 `employee_department` とその略称 `employee_office`、電話帳の名前 `book_name`、点呼の印 `tenko_kinds` とそれが画面の自動の印か `tenko_auto` (alc-migrations 293)、番号が LINE WORKS に在ったか `lineworks_match` (`none`・`one`・`many`。まだ引いていなければ null。alc-migrations 281)、電話の時の車両の位置 `position` (`{at, address, speed, vehicle_name}` か null。7 日以内) 付き)。POST は手入力の 1 件 (201 `{id}`) |
| `/api/tenko/phone-calls/{id}` | PUT・PATCH・DELETE | PUT は自動の 1 件 (id は画面が決める。空いている欄だけを埋める)・PATCH は書き直し (自動の行は名前とメモと点呼の印 `tenko_kinds` = `pre`・`mid`・`post` だけ。印は送らなければ今のまま。`tenko_auto: true` を添えると印だけを書き、人が付けた印は変えない)・DELETE は 1 件を消す (番号・名前・メモは値ごと消える) (どれも 204、無ければ 404)。番号が入ったとき、社員と結び付かなければ (LINE WORKS に無い番号も)、notify のグループ「着信の名前なし」の人へ LINE WORKS で知らせる (着信 1 件につき 1 回。電話帳に在る番号・人が名前を書いた番号は知らせない。alc-migrations 277) |
| `/api/tenko/phone-calls/history` | POST | 携帯の中の着信履歴で、記録の無い着信だけを足す (200 `{added}`)。`{relink:true}` なら社員だけを引き直す (`{added:0, linked}`) |
| `/api/tenko/phone-calls/{id}/positions` | GET | かけてきた社員の、鳴り始めの前後 60 分の車両の位置 `{points: [{at, latitude, longitude, address, speed, state, vehicle_name}]}` (7 日以内。社員が決まっていなければ空、着信が無ければ 404) |
| `/api/tenko/phone-calls/{id}/lineworks-owner` | GET | 着信の番号の持ち主 (LINE WORKS の人) `{name, linked}` (`name` は無ければ null。`linked` = 社員と結び付いているか)。1 人に決まらなければ 404、LINE WORKS に聞けなければ 502。席の鍵は、席に今の運行管理者が居なければ 403 `no_seat_manager`。dev端末は 403 |
| `/api/tenko/phone-calls/{id}/link` | POST | その持ち主と社員を結び付ける `{employee_id}` → 204 (血圧の通知の設定に書き、`bp_notify_link_changes` に 1 行残す。alc-migrations 282)。403 は上のほか `needs_admin` (席の鍵では、運行管理者・システム管理者の社員に結び付けられない)、409 `lineworks_user_taken`・`employee_linked`、404 `employee_not_found` |
| `/api/tenko/phone-calls/phone-book` | GET・POST | 電話帳 (alc-migrations 278)。GET は `{entries: [{id, number, name, updated_at}]}` (名前の順)。POST は `{number, name}` → 201 `{id}` (同じ番号が在れば名前を書き換えて 200) |
| `/api/tenko/phone-calls/phone-book/{id}` | DELETE | 電話帳の 1 件を行ごと消す (204、無ければ 404) |
| `/api/tenko/measurement-marks` | PUT | 検知器の測定 1 件の点呼の印の置き換え (alc-migrations 280。運行管理者席の鍵と admin だけ)。`{source: "legacy"\|"session", ref, employee_code, measured_at, tenko_kinds, tenko_auto?, sheet_date?, sheet_vehicle?}` (空なら消す。204。`tenko_auto: true` = 画面の自動の印で、人が付けた印は変えない)。`ref` は `session` = 点呼の id、`legacy` = `<社員番号> <YYYY/MM/DD HH:MM:SS>`。知らない欄は 400 (旧検知機のアルコールの値を受けない)。本番の印の在る測定へ dev端末から書くと 409 `conflict` |
| `/api/tenko/measurement-marks/lookup` | POST | `{from, to, rows: [{employee_code, measured_at}]}` (8 日・500 件まで) → `{marks: [{source, ref, employee_code, employee_name, measured_at, tenko_kinds, tenko_auto, sheet_date, sheet_vehicle, vehicle}], vehicles: [{at, vehicle_name} か null]}`。`marks` は期間の中の印の付いた測定の全部、`vehicles` は rows と同じ順。車両は測った日 (日本時間) の一番近いデジタコの記録 (7 日以内) |
| `/api/tenko/employee-instructions`・`/{id}` | GET・POST・PUT・DELETE | 遠隔点呼で始める業務前の点呼の、乗務員ごとの指示事項 (alc-migrations 300。点呼受付で登録する。運行管理者席の鍵・admin・ログインした運行管理者だけ)。`{employee_id, instruction, mode, starts_on, ends_on}`、`mode` は `once` (次の 1 回)・`period` (両端を含む日本時間の日)・`until_deleted`。GET はこれから出る分だけ。PUT は id が新しくなる。全員に共通の文は `/api/tenko/settings` の `remote_instruction` |
| `/api/tenko/instruction-history` | GET | 遠隔点呼の指示事項の登録の履歴 (alc-migrations 301。共通・乗務員ごと。新しい順に 200 件)。`{history: [{id, employee_name, employee_code, instruction, mode, starts_on, ends_on, state, created_at, created_by_name, ended_at, ended_by_name}]}`、`state` は `active`・`scheduled`・`expired`・`used`・`changed`・`deleted` |
| `/api/tenko/manager-short-names` | GET・PUT | 運行管理者の略称 (alc-migrations 287。点呼簿の点呼者。運行管理者席の鍵・admin・ログインした運行管理者だけ)。GET は在籍で役割に manager を含む社員 `{managers: [{employee_id, name, short_name}]}` (社員コードの順。`short_name` は無ければ null)。PUT は `{employee_id, short_name}` (20 文字まで。空なら消す。204。在籍の運行管理者でなければ 400 `invalid_employee`) |
| `/api/tenko/manager-shifts`・`/{id}` | GET・POST・PUT・DELETE | 運行管理者の勤務割のシフト (alc-migrations 288・290。運行管理者席の鍵・admin・ログインした運行管理者だけ)。GET は `{offices: [{id, name, company_name}], groups: [{id, office_id, name, sort_order}], shifts: [{id, office_id, group_id, name, start, end, sort_order}]}` (時刻は `HH:MM`、消したものを除く)。POST `{office_id, group_id?, name, start, end, sort_order?}` → 201、PUT は同じ本文 (営業所は変えない。`group_id` は送った値・省略は null) → 200、DELETE は論理削除 → 204。無い・消したシフトは 404、同じ営業所の今のグループでなければ 400 `invalid_group` |
| `/api/tenko/manager-shift-groups`・`/{id}` | POST・PUT・DELETE | シフトのグループ (alc-migrations 290。同じ鍵)。POST `{office_id, name, sort_order?}` → 201、PUT `{name, sort_order?}` → 200 (営業所は変えない)、DELETE は論理削除 (そのグループの今のシフトも消す) → 204。無い・消したグループは 404。一覧は `GET /api/tenko/manager-shifts` の `groups` |
| `/api/tenko/manager-roster` | GET・PUT | 運行管理者の勤務割 (同じ鍵)。GET `?office_id=&from=&to=` (62 日まで) は `{groups: [... , deleted], shifts: [... , deleted], entries: [{date, shift_id, employee_id, name, short_name}]}`。GET は `days: [{date, group_id}]` (日のグループ。alc-migrations 291 の `manager_duty_days` の行のある日だけ、無い日 = グループ未定) も返し、`groups` には期間の日のグループが指す消したものも出る。PUT `{office_id, group_id?, dates (1〜62), entries: [{shift_id, employee_id \| null}] (1〜20。`group_id` を送れば 0〜20)}` → 204 (null は消す)。`group_id` が uuid = 日のグループにし、シフトが全部そのグループかを検め、その日のほかのグループの行を消してから入れる・null = 日をグループ未定に戻し、グループの付いたシフトの行を消す (entries はグループなしのシフトだけ)・送らない = 各日のグループと合わないシフト (未定の日のグループ付き、グループの日のグループなし) は全体を 400 `invalid_day_group`。400 は `invalid_office`・`invalid_group`・`invalid_shift`・`invalid_day_group`・`invalid_employee`・`invalid_date`・`too_many` など |
| `/api/tenko/office-short-names` | GET・PUT | 営業所の略称 (alc-migrations 279。運行管理者席の鍵と admin だけ)。GET は在籍の社員の部門 `{offices: [{source, code, name, short_name}]}` (コードの順。`name`・`short_name` は無ければ null)。PUT は `{source: "ichiban_dept", code, short_name}` (20 文字まで。空なら消す。204) |
| `/api/tenko/sheet-runs` | GET・PUT | 点呼簿 (Excel) の振り分けの、営業所ごと・日ごとの最後の実行の記録 (alc-migrations 296。運行管理者席の鍵と admin だけ)。GET は `?from=&to=` (`YYYY-MM-DD`、両端を含む) → `{runs: [{office_id, sheet_date, ran_at, auto_count, undecided_count, unknown_count}]}`。PUT は `ran_at` を除く同じ形で、その営業所のその日を今の時刻で上書き (204。営業所が無ければ 404。dev 端末は残さない) |
| `/api/tenko/phone-call-phones/{mac}` | PUT | 携帯の名前 `{name}` (空なら消す。204) |
| `/api/tenko/dashboard` | GET | ダッシュボード (件数と予定超過) |
| `/api/tenko/daily-health-status` | GET | 日々の健康状態 (`?date=`、省略は JST の今日) |
| `/api/tenko/driver-info/{employee_id}` | GET | 乗務員情報 (点呼で見せる項目) |
| `/api/tenko-call/numbers` | GET・POST | 点呼の電話の番号 (テナントで絞る) |
| `/api/tenko-call/numbers/{id}` | DELETE | 番号の削除 (204) |
| `/api/tenko-call/drivers` | GET | 点呼の電話の乗務員 (テナントで絞る) |

点呼の電話のアプリ (テナントのヘッダー無し。テナントは点呼用の番号・電話番号から引く):

| path | method | 中身 |
|---|---|---|
| `/api/tenko-call/register` | POST | 乗務員の登録 (未登録の番号は 400 と文言) |
| `/api/tenko-call/tenko` | POST | 点呼の位置の記録 (未登録の電話番号は 404) |

ほかの worker から Service Binding で届くだけの口 (`/api` の外。auth-worker の振り分けには載せない。`X-Tenant-ID` が要る):

| path | method | 中身 |
|---|---|---|
| `/internal/webhooks/fire` | POST | 点呼の節目の webhook を預かる (202。測定の口が段を進めたときに渡す。送るのは応答の後) |

## 開発

`CLAUDE.md` のコマンドを参照。デプロイは `.github/workflows/deploy.yml` (main = staging、タグ `v*` = 本番)。
