---
name: x-api-budget
description: >-
  X API を呼ぶコードを足す・変えるとき、リロードやポーリングの頻度を決めるとき、
  取得件数 (max_results) を変えるとき、キャッシュやレートリミットの持ち方を変えるときに使う。
  1 操作あたり何 resource 課金されるか、残高が尽きるとどう見えるかを扱う。
---

# x-api-budget

X API はプリペイド残高からの従量課金。このリポジトリで API 呼び出しに触るときは、
機能の前にまず請求を数える。

ここには判断の規範だけ置く。詳細は 2 つの reference に分けてある。

- `reference/pricing.md` — **X 側の課金仕様**。単価表、出典と更新の仕方、
  dedup と月次上限の原文、`GET /2/usage/tweets` の叩き方、実測ログ
- `reference/app-behavior.md` — **twigpui 側の挙動**。1 操作あたりのリクエスト数、
  レートリミットの追従、消費集計 (`usage.json`)、ローカルキャッシュ

エンドポイントの契約と実挙動 (どの scope で何が届くか、パラメータの綴り、4xx の読み方)
は `x-api-endpoints` が担当する。

## 最初に読むべき一行

**課金の単位はリクエストではなく resource。読み取りは「返ってきた件数」で課金される。**

2026-08-23 の実測。`GET /2/lists/:id/tweets?max_results=100` を **1 本**撃ったら、
project の日次カウンタが 20 から 119 へ動いた。返却は 98 件。

だから `max_results` は表示の設定ではなく**支出の設定**。20 から 100 に上げることは、
1 回の取得の値段を 5 倍にすることと同じ。取得件数に触るときは必ずここに戻る。

書き込み (投稿・いいね・リポスト・削除) はリクエスト単位のまま。

## 数え方の規範

- **同じ resource は UTC の 1 日で 1 回しか課金されない。**
  リロードを連打しても増えるのは新着の分だけ。ただし日をまたげば同じ post に再び課金される。
  ローカルキャッシュが効いているのはそっちの側で、dedup の代わりにはならない。
- **`includes` の中身を「タダ」と書かない。** リポストの元投稿 (`includes.tweets`) が
  Post として課金されていないことは実測済み。**`includes.users` は未解決**で、
  `GET /2/usage/tweets` では測れない (Post 専用のカウンタのため)。
- **自分のデータは他人の投稿の 5 分の 1** (Owned Reads)。用途を自分のアカウント側へ
  寄せると桁が変わる。

## 1 操作あたりの見込み

`max_results` の既定は 20 (`X_MAX_RESULTS`)。同日 dedup があるので、
下の resource 数は**すべて新着だった場合の上限**。

| 操作 | リクエスト | resource (上限) |
| --- | --- | --- |
| 起動・リロード | 2 | Owned 1 (`/users/me`、30 日キャッシュで通常 0) + Posts 20 |
| 「Load older」1 クリック | 1 | Posts 20 |
| `--fetch-only` | 2 | Users 1 (`target_username` の解決) + Posts 20 |
| 「Show thread」1 クリック | 最大 5 | Posts 最大 5 |
| 自動更新 1 ポーリング (#21) | source ごとに 1 | source ごとに Posts 20 (実測の平均は 13〜17)。1 日の予算に達したら 0 |
| 「N new posts」バーを押す | 0 | 0 |
| ステータスバーから手動同期 (#174) | 1〜数本 | Owned 1 (count の probe) + Owned「前回からの増分 + 1」(5 以上)。台帳が無い・検算が外れた・unfollow があったときだけ Owned フォロー全件。members の台帳が無い初回だけ Users List 全件 |

`GET /2/tweets?ids=` は 1 リクエストで 100 件まで束ねられるが、**課金は件数のまま**。
まとめて減るのはリクエスト本数と待ち時間であって、請求ではない。

### 自動更新 (#21) の課金の読み方

**ポーリング 1 回はほぼ `max_results` 件ぶんの支出と数える。** `GET /2/lists/:id/tweets` は
`since_id` を取らないので毎回先頭ページを読み直す。同日 dedup は効くが、流れの速い list では
返ってきた 20 件のほとんどが新着になる。

以前ここには「間隔を詰めても総額はほぼ動かない」と書いてあった。本番のログ (3 分間隔) が否定した。

| 日 (UTC) | list のポーリング | 課金 Posts | 1 回あたり |
| --- | --- | --- | --- |
| 2026-09-23 | 122 回 | 1,532 (約 $7.7) | 12.6 件 |
| 2026-10-30 | 18 回 (51 分) | 303 (約 $1.5) | 16.8 件 |

- **`auto_refresh_interval_seconds` は支出のつまみ。** 既定は 1 時間。間隔を空けると
  その間の投稿の一部は取得されず、timeline に抜けができる。それが節約の中身。
  footer のカウントダウンからも選べ (`src/ui/interval_picker.rs`)、選んだ値は設定に勝つ
- **`daily_post_budget` は 1 日の上限。** 既定は 200 件 (約 $1)。今日の Posts が達すると
  自動更新は次の UTC 深夜まで何も送らない (`usage::budget_resets_at`)。判定はポーリングの
  前なので、最後の 1 回ぶん (`max_results` × source 数) は超えうる。手動の操作は止めない
- **UTC 日付が変わると先頭 1 ページが再課金される** (上限 `max_results`)

`X_AUTO_REFRESH=false` でループ自体が起動しない。切れば自動更新の課金はゼロになる。

### 手動同期 (#174) はこのアプリで一番高いクリック

ステータスバーの「List sync:」を押すと同期が始まる。フォロー一覧は #289 で先頭だけ読むようになった。
`sync_following.json` (state dir) が最後の全件読みの一覧を順序つきで、そのときの probe の count と一緒に
持つ。diff のたびに count を probe し (Owned 1)、台帳がこのアカウントのもので count が台帳以上なら
`max_results = clamp(増分 + 1, 5, 100)` で先頭から読み、台帳が知っている id に当たるまでページする
(ページ数は ceil((増分 + 1) / max_results) まで)。検算は 2 つ: 当たった id が台帳の先頭と同じ、
かつ 台帳の count + 新規の件数 == 今回の count。通れば新規 ++ 台帳を following とし台帳を更新する。
外れたとき、count が減ったとき (unfollow)、台帳が無いとき、probe が失敗したときは
従来どおり **Owned で全件読み** (フォロー数千件なら 1 クリックでドル単位) で台帳を作り直す。
全件読みは endpoint が新しく follow した順に返す実測 (`x-api-endpoints` の endpoints.md、2026-09-22)
に乗っているが、順序の前提が外れても検算が毎回はじいて全件読みに戻るだけで、誤った diff にはならない。

`--reread` と手動起動も台帳を通る。全件を読み直したいときは `sync_following.json` を消す
(members の台帳と同じ)。数が同じまま入れ替わった場合 (1 follow + 1 unfollow) は次の count 変化か
手動起動まで見逃す。先頭を毎回読んで拾う案は #289 で採らなかった — probe を Owned 1 件のままにするため。

List の member 側は 10 倍高い (Users $0.010) ので、読むのは台帳 (`sync_members.json`) が無い
初回だけにしてある。以降は台帳から diff を取り、古さでは読み直さない。タイマーでの自動同期は
既定で off (`auto_sync_list`)。読み取りの経路は `reference/app-behavior.md` にある。
**members の全件読みを自動で走らせる変更は入れない。** 残高が足りないと途中の 402 で何も残らない
(`reference/pricing.md` 実測ログ 5 がその実例)。

だから 2 段クリックにしてある (`x-api-budget` の「押す前に最悪ケースを UI に出す」)。
1 クリック目で課金の内容を出し、2 クリック目で初めて撃つ。

**間隔だけを外す。** 手動起動は `sync_interval_seconds` を無視するが、
レートリミットと「未消化の plan があればそれを先に流す」順序はそのまま
(`schedule::next_step` の precedence を触っていない)。
つまり catch-up の途中で押しても読み直しは走らず、支払い済みの plan の続きになる。
読みを買い直すのは plan が空のときだけ。

**tick が走っている間は押せない。** `SyncStatus::Working` の間クリックを拒否する。
task slot を差し替えても実行中の tick は止まらない (background thread で同期実行される) ので、
拒否しないと両側の全件読みを二重に買う。

## 新しい呼び出しを足すときの規則

- **ポーリングや自動更新を足すなら、取得間隔とキャッシュを必ずセットで設計する。**
  間隔だけ決めてキャッシュを後回しにすると、そのまま課金が線形に増える。
- **件数が可変なら先に最悪ケースを数える。** フォロー一覧の全件取得のように
  ページングが伸びるものは、resource 数がそのまま請求になる。
- ユーザーのクリック 1 回で複数リクエストが飛ぶなら、**押す前に最悪ケースを UI に出す**
  (「Show thread (up to 5 requests)」がその形)。件数で課金される以上、この表示は
  今もリクエスト数のままで、resource 数の上限ではない (「Show thread」はリクエストと
  resource がほぼ 1 対 1 なので実害は小さいが、直すなら request 数ではなく resource 数
  の見込みを出す)。

## アプリの消費集計 (`src/usage/`)

#162 で resource 単位に直した。数える場所は `x_api::client::XClient::send_with_retry`
の 1 か所のまま (`usage::record_response`)。レスポンス body の `data` から実際に
返ってきた id を数え、`(種別, id)` をキーに UTC 24 時間で重複排除する — このスキルが
書いている X 側の dedup (`pricing.md`) をそのまま再現したものだ。書き込みは今も
request 単位 (`Endpoint::kind()` が `Write` を返すもの)。

種別 (`usage::ResourceKind`) は Posts/Users/Owned/Write の 4 つ。footer と
`daily_post_budget` が見せるのは **Posts の resource 数だけ** — X の
`project_usage` と同じ単位で、Developer Console の数字と直接照合できる。
Users/Owned/Write は `--usage` の JSON (`by_kind`) に残るが、ヘッダには出ない。

`Endpoint::kind()` は 1 か所で安全側 (高い方の単価) に倒している: `Timeline` は
見ている相手が自分自身の post でも Posts ($0.005) のまま (`Owned Reads` $0.001 に
仕分けない)。著者と自分の id を突き合わせるコストを払わないための意図した
過大見積りで、`src/usage/kind.rs` に `ponytail:` コメントで天井と上げ方を残してある。

`Following` は Owned ($0.001)、`ListMembers` は Users ($0.010)。種別が違うので dedup も別で、
following で返ったアカウントを list_members がもう一度返せば、もう一度数える
(`reference/pricing.md` 実測ログ 5)。**list の member を読むのは following の 10 倍高い。**

`GET /2/usage/tweets` (Post 消費のみ、app-only Bearer 必須) や Developer Console の
明細と突き合わせて裏取りしたい手順は `reference/pricing.md` を見よ。

## 残高が尽きたとき

`429` が返り、本文が `UsageCapExceeded` になる。レートリミットの `429` とは別物で、
待っても回復しない。エラー変換はこの 2 つを取り違えないこと。

## キャッシュとレートリミットの分離

ホームタイムラインと単一ユーザーのタイムラインは、**同じ user id でも中身が違う**。

- キャッシュは `Paths::home_timeline_file` と `Paths::timeline_file` に分けてある。
  片方に寄せると、表示中のタイムラインが別モードの結果で上書きされる。
- レートリミットは `/users/me` とホームタイムラインを**それぞれ独立した `Endpoint`** として
  追跡する。エンドポイントを足したら `Endpoint` も足す。

`--fetch-post` はタイムラインキャッシュを読まないし書かない。
任意の post id は「一度引かれるだけ」のアクセスパターンで、
同じアカウントのタイムラインを繰り返し引くのとは性質が違うため。

## アプリの資格情報は 1 種類

アプリが使うのは OAuth 2.0 Authorization Code (ユーザーコンテキスト) だけ。
アプリ専用 Bearer トークンは #33 で廃止した。

例外は `GET /2/usage/tweets` で、これだけは app-only Bearer でしか叩けない。
アプリの経路ではなく、計測のための別経路として扱う。

## テスト

**テストはネットワークを叩かない。** パースとエラー変換をフィクスチャ JSON で検証する。
テストが課金を発生させないことを保ちつづける。
