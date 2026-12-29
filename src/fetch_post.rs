//! headless な `--fetch-post <id-or-url>[,...]` (#42): id で post を取得して
//! JSON で stdout へ印字する｡引数の parse と取得がここにあり､argv から
//! フラグの値を探すのは `main` が担う｡

use std::collections::HashSet;

use crate::{config, oauth, paths, x_api};

/// `--fetch-post` (#42) のトークン一つから post id を取り出す: id そのもの
/// (trim すると全部数字)､あるいは status URL の id 部分 — `.../status/<id>`
/// に､それ自体が数字でない何かが続く形 (`/photo/1`､`?s=...` のクエリ文字列､
/// あるいは何も無し)｡`x.com` と `twitter.com` のどちらのリンクでも働く｡
/// 両者は同じ `/status/<id>` のパス形状を共有しているからで､scheme と host
/// は一切見ない｡これはどのトークンなら API へ送る価値があるかを整えるだけで
/// — id が実在するかの検証はしない｡それはリクエスト自体が本当の検査である｡
/// それ以外は空入力 (例えば引数に紛れたカンマ) も含めて `None`｡
fn extract_post_id(token: &str) -> Option<String> {
    let trimmed = token.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Some(trimmed.to_string());
    }
    let after_marker = trimmed.split("/status/").nth(1)?;
    let id: String = after_marker
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if id.is_empty() { None } else { Some(id) }
}

/// `--fetch-post` (#42) の引数を､それが名指す post id へ parse する — 裸の
/// id､完全な status URL､あるいはそのどちらかをカンマで並べた混合｡issue 自身
/// の "決めること" の表が､id だけでなく両方を受け付けると決めている (実際に
/// 手元にあるのはたいていリンクだから)｡各トークンは [`extract_post_id`] が
/// 解決する｡認識できない最初の一つは黙って落とさず parse 全体を失敗させる｡
/// 想定より短い id の列は､ここが一度だけ撃つリクエストが頼まれたより少ない
/// post しか対象にしない結果を､理由の手がかり無しに招くからだ｡
fn parse_post_ids(arg: &str) -> Result<Vec<String>, String> {
    let ids: Vec<String> = arg
        .split(',')
        .map(|token| {
            extract_post_id(token).ok_or_else(|| format!("could not find a post id in {token:?}"))
        })
        .collect::<Result<_, _>>()?;

    // #112: API に拒ませるのではなく､ここで拒む｡上限を超えると X はリクエ
    // スト全体を拒否するので､どちらにせよ呼び出し側は何も払わない -- だが
    // 400 は､件数が原因だという手がかりの無い不透明な API エラーとして届き､
    // 明らかな次の一手 (リトライ) はリクエストを一つ費やして同じように失敗
    // する｡数を言うことが直し方のすべてである｡
    if ids.len() > MAX_POST_IDS {
        return Err(format!(
            "{} ids given; `GET /2/tweets?ids=` accepts at most {MAX_POST_IDS} per request. \
             Split the list and run it again.",
            ids.len()
        ));
    }
    Ok(ids)
}

/// `GET /2/tweets?ids=` が一回のリクエストで受け取る id の数 (#112)｡
///
/// これを超えて分割すると､一回の起動に対し有料のリクエストが複数になる｡
/// それは別の機能であって `--fetch-post` が要るものではない: これは開発時の
/// 参照であり､アプリの中に一度に一握り以上を求めるものは無い｡
/// `cache::fetch_thread` の walk は呼び出しごとに id を一つ渡すので､
/// こちらもここへは届かない｡
const MAX_POST_IDS: usize = 100;

/// `requested` のうち `items` に現れなかったものを — 削除された､保護されて
/// いる､あるいは他の理由で API のレスポンスに無い — `requested` 自身の順で
/// 返す｡[`run`] が stderr へ印字する "N of M found" の行にだけ使われる｡
/// stdout は常に返ってきたものだけをそのまま印字し､残りにプレースホルダの
/// 項目は置かない｡
fn missing_ids(requested: &[String], items: &[x_api::TimelineItem]) -> Vec<String> {
    let present: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    requested
        .iter()
        .filter(|id| !present.contains(id.as_str()))
        .cloned()
        .collect()
}

/// 取得した post を `--fetch-post` (#42) の stdout 向けに整形済み JSON と
/// して描く — 出力形式はこれだけで､人が読む形式を併設しなかった理由は
/// [`run`] の doc コメントを見よ｡`serde_json::to_string_pretty` の薄い
/// ラッパで､[`run`] のネットワーク呼び出しを通さずに印字されるものの形
/// をテストが確かめられるよう独立させてある｡`main` の `usage_only` が自身の
/// JSON 出力に対して既に当てているのと同じ理屈だ｡
fn render_fetch_post_json(items: &[x_api::TimelineItem]) -> serde_json::Result<String> {
    serde_json::to_string_pretty(items)
}

/// `--fetch-post <id-or-url>[,...]` (#42) のために､id で post を一つ以上
/// 取得して JSON で stdout へ印字する — 例えば `x.com` 自身が `WebFetch` に
/// 402 を返す (issue 自身の動機) ため､人が貼り付けなくても Claude Code の
/// セッションが特定の post の本文を読めるようにする｡返すのはプロセスの
/// 終了コード｡
///
/// [`x_api::XClient::tweets_by_id`] を通す — `cache::fetch_thread` の親
/// チェーンの walk が使うのと同じ呼び出し (#12) — id ごとに一リクエストでは
/// なく､要求された id をすべてカンマ区切りの `ids=` 一つに繋いで渡す｡
/// `GET /2/tweets?ids=` は既にカンマ区切りの列を受け取るので､その呼び出しを
/// 手を入れずに再利用している: 五つの id の取得でもちょうど一リクエストで､
/// `cache::fetch_thread` と同じ `Endpoint::TweetById` (#10) の下で追跡され､
/// #18 の usage 追跡が自動で数える｡どちらも他のあらゆる読み取りと同じように
/// [`x_api::XClient::get`] を通るからだ｡
///
/// **timeline のキャッシュ (#9) は意図的に完全に迂回する — そこから何も
/// 読まず､そこへ何も書かない｡** あのキャッシュは､リロードのたびに同じ
/// アカウントの timeline を取り直すのを避けるためにある｡任意の post id は
/// その繰り返しアクセスの性質を共有しない: たいていリンクされていた場所から
/// 一度引かれるだけで､二度と引かれない｡キャッシュするなら､eviction の
/// 筋書きの無い id を鍵とする新しいファイルを作るか､無関係な post を何の
/// 関係も無いアカウント単位の timeline ファイルへ押し込むかになる｡最も
/// 擁護しやすい選択は､これが要する一リクエストを常に費やし､結果を決して
/// 永続化しないことだ｡
///
/// 要求された id が何個であっても常にちょうど一リクエストを費やし (上の
/// `tweets_by_id` の理屈を見よ)､要求した id のうち実際にいくつ返ってきたか
/// と並べて stderr へ報告する — `main` の `fetch_only` のキャッシュ hit/miss
/// の行にならったもので — 費用と収穫が曖昧にならないようにする｡それが issue
/// 自身の完了条件である｡stdout へ印字するのは JSON だけだ: issue の動機は
/// 端末の前の人間ではなくこの出力を読むツールであり､`--usage` が既に同じ
/// 理由で同じ選択をしている｡だから別の `--json` フラグも､人が読む既定も
/// 足していない｡
pub(crate) fn run(config: &config::Config, paths: &paths::Paths, arg: &str) -> i32 {
    let ids = match parse_post_ids(arg) {
        Ok(ids) => ids,
        Err(message) => {
            eprintln!("--fetch-post: {message}");
            return 1;
        }
    };

    let resolution = match oauth::resolve_credential(config, paths, oauth::unix_now()) {
        Ok(resolution) => resolution,
        Err(error) => {
            eprintln!("could not resolve a credential: {error:#}");
            return 1;
        }
    };
    // #54: 更新できなかった保存済みセッションは､ここでも声に出して言う価値
    // がある — headless な実行には､代わりにそれを見せるヘッダのバナーが
    // 無い｡
    if let Some(demotion) = &resolution.demotion {
        eprintln!("{}", oauth::describe_demotion(demotion));
    }
    let Some(credential) = resolution.credential else {
        // `main` の `fetch_only` の同じ箇所を見よ: サインインにはブラウザが
        // 要る (#33)｡
        eprintln!(
            "no signed-in session is available. Run twigpui without --fetch-post and click \
             \"Sign in with X\" once; this flag reuses the session that leaves behind."
        );
        return 1;
    };

    let client = x_api::XClient::renewing(credential.session);
    let joined_ids = ids.join(",");
    match client.tweets_by_id(paths, &joined_ids, oauth::unix_now()) {
        Ok(items) => {
            let missing = missing_ids(&ids, &items);
            let missing_note = if missing.is_empty() {
                String::new()
            } else {
                format!(" (missing: {})", missing.join(", "))
            };
            eprintln!(
                "1 API request spent, {} of {} post(s) found{missing_note}",
                items.len(),
                ids.len(),
            );
            match render_fetch_post_json(&items) {
                Ok(json) => {
                    println!("{json}");
                    0
                }
                Err(error) => {
                    eprintln!("could not serialize the fetched post(s): {error}");
                    1
                }
            }
        }
        Err(error) => {
            eprintln!("fetch failed: {error:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_post_id_accepts_a_bare_id() {
        assert_eq!(
            extract_post_id("1700000000000000001"),
            Some("1700000000000000001".to_string())
        );
    }

    #[test]
    fn extract_post_id_trims_surrounding_whitespace() {
        assert_eq!(
            extract_post_id("  1700000000000000001  "),
            Some("1700000000000000001".to_string())
        );
    }

    #[test]
    fn extract_post_id_reads_the_id_out_of_an_x_status_url() {
        assert_eq!(
            extract_post_id("https://x.com/jack/status/20"),
            Some("20".to_string())
        );
    }

    #[test]
    fn extract_post_id_reads_the_id_out_of_a_twitter_status_url() {
        assert_eq!(
            extract_post_id("https://twitter.com/jack/status/20"),
            Some("20".to_string())
        );
    }

    #[test]
    fn extract_post_id_stops_at_a_trailing_path_segment() {
        assert_eq!(
            extract_post_id("https://x.com/jack/status/20/photo/1"),
            Some("20".to_string())
        );
    }

    #[test]
    fn extract_post_id_stops_at_a_trailing_query_string() {
        assert_eq!(
            extract_post_id("https://x.com/jack/status/20?s=20"),
            Some("20".to_string())
        );
    }

    #[test]
    fn extract_post_id_rejects_neither_an_id_nor_a_status_url() {
        assert_eq!(extract_post_id("not-a-post"), None);
    }

    #[test]
    fn extract_post_id_rejects_empty_input() {
        assert_eq!(extract_post_id(""), None);
        assert_eq!(extract_post_id("   "), None);
    }

    #[test]
    fn parse_post_ids_accepts_a_single_id() {
        assert_eq!(parse_post_ids("20"), Ok(vec!["20".to_string()]));
    }

    #[test]
    fn parse_post_ids_splits_a_comma_separated_list() {
        assert_eq!(
            parse_post_ids("20,30"),
            Ok(vec!["20".to_string(), "30".to_string()])
        );
    }

    #[test]
    fn parse_post_ids_accepts_a_mix_of_ids_and_urls_with_whitespace() {
        assert_eq!(
            parse_post_ids(" 20 , https://x.com/jack/status/30 "),
            Ok(vec!["20".to_string(), "30".to_string()])
        );
    }

    #[test]
    fn parse_post_ids_accepts_the_maximum_id_count() {
        let arg = (1..=100)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse_post_ids(&arg).map(|ids| ids.len()), Ok(100));
    }

    #[test]
    fn parse_post_ids_rejects_more_ids_than_one_request_accepts() {
        // #112: 上限を超えると X はリクエスト全体を拒否するので､間違えても
        // 費用はかからない -- だがメッセージが上限を名指ししなければ､目に
        // 見える症状は不透明な 400 だけになる｡
        let arg = (1..=101)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let message = parse_post_ids(&arg).expect_err("101 ids must be refused");
        assert!(message.contains("101"), "{message} must name the count");
        assert!(message.contains("100"), "{message} must name the limit");
    }

    #[test]
    fn parse_post_ids_rejects_an_empty_argument() {
        assert!(parse_post_ids("").is_err());
    }

    #[test]
    fn parse_post_ids_rejects_a_token_that_is_neither_an_id_nor_a_url() {
        assert!(parse_post_ids("20,not-a-post").is_err());
    }

    fn item(id: &str) -> x_api::TimelineItem {
        x_api::TimelineItem {
            id: id.to_string(),
            text: format!("text of {id}"),
            created_at: None,
            author_name: format!("Author {id}"),
            author_username: format!("author{id}"),
            reposted_by: None,
            quoted: None,
            replied_to: None,
            metrics: None,
            links: Vec::new(),
            author_avatar_url: None,
            original_post_id: None,
            media: Vec::new(),
        }
    }

    #[test]
    fn missing_ids_is_empty_when_every_requested_id_came_back() {
        let requested = vec!["1".to_string(), "2".to_string()];
        let items = vec![item("1"), item("2")];
        assert_eq!(missing_ids(&requested, &items), Vec::<String>::new());
    }

    #[test]
    fn missing_ids_reports_ids_absent_from_the_response() {
        let requested = vec!["1".to_string(), "2".to_string(), "3".to_string()];
        let items = vec![item("1"), item("3")];
        assert_eq!(missing_ids(&requested, &items), vec!["2".to_string()]);
    }

    #[test]
    fn render_fetch_post_json_prints_the_fetched_posts_as_a_json_array() {
        let items = vec![item("1")];
        let json = render_fetch_post_json(&items).unwrap();
        assert!(json.contains("\"id\": \"1\""));
        assert!(json.contains("\"text\": \"text of 1\""));
        assert!(json.contains("\"author_username\": \"author1\""));
    }

    #[test]
    fn render_fetch_post_json_prints_an_empty_array_for_no_posts() {
        let items: Vec<x_api::TimelineItem> = Vec::new();
        assert_eq!(render_fetch_post_json(&items).unwrap(), "[]");
    }
}
