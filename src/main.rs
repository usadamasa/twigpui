//! twigpui — gpui で書いた macOS 専用､開発用途のみの X (Twitter)
//! タイムラインビューア｡
//!
//! この binary crate がアプリケーション全体である: `ui` がウィンドウを描き､
//! `menu` がキーバインドとメニューバーを持ち､`x_api` が X と話し､
//! `cache`/`usage`/`rate_limit` が resource 単位の課金を抑え､そしてこの
//! モジュールがエントリポイントと､headless な `--fetch-only` / `--usage` の
//! 経路を担う (`--fetch-post` は `fetch_post`)｡

// テストの中の `unwrap` は読める assertion であって潜んだ panic ではない —
// Cargo.toml の厳しい lint は実際に出荷されるコードに向いている｡#47 は同じ
// 理屈をもう三つに広げる: fixture をリテラルの index で引くこと､リテラルの
// 文字列を slice すること､到達してはならない `match` の腕での `panic!` は､
// テストの中ではどれも *assertion* である｡panic するテストは失敗したテスト
// であり､それは仕組みが働いている証拠だ — これらの lint が `src/` で見つける
// ためにある､リモート入力に潜んだクラッシュではない｡
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::panic
    )
)]

mod activity;
mod assets;
mod avatar;
mod browser;
mod cache;
mod compose;
mod config;
mod fetch_post;
mod fixture;
#[cfg(feature = "headless-shot")]
mod headless_shot;
mod image_cache;
mod like;
mod log;
mod media;
mod menu;
mod oauth;
mod paths;
mod perf;
mod profile;
mod rate_limit;
mod repost;
mod sync;
mod theme;
mod thread;
mod toggle;
mod ui;
mod url;
mod usage;
mod window_state;
mod x_api;

use std::io::IsTerminal as _;

use gpui::{AppContext as _, TitlebarOptions, WindowBounds, WindowOptions};

fn main() {
    let config = match config::Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            report_startup_error(&format!("{error:#}"));
            std::process::exit(1);
        }
    };
    // `Config::from_env` がこれらのディレクトリを既に解決して作っている —
    // ここで計算し直せば (安価で､env var に対して純粋)､OAuth トークン
    // ストアのためだけに `Paths` を `Config` に通さずに済む｡
    let paths = match paths::Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => {
            report_startup_error(&format!("{error:#}"));
            std::process::exit(1);
        }
    };

    // ウィンドウ無しで認証情報と接続性を確かめるための headless な取得｡
    if std::env::args().any(|arg| arg == "--fetch-only") {
        std::process::exit(fetch_only(&config, &paths));
    }

    // headless な単一 post の参照 (#42): `--fetch-post <id-or-url>[,...]`｡
    // このフラグは在るかどうかだけでなく後続の値が要るので､上の boolean な
    // フラグのような `std::env::args().any(...)` ではなく､一度 `Vec` に
    // 集めている｡
    let args: Vec<String> = std::env::args().collect();
    match fetch_post_arg(&args, "--fetch-post") {
        FetchPostArg::Absent => {}
        FetchPostArg::Value(arg) => std::process::exit(fetch_post::run(&config, &paths, arg)),
        FetchPostArg::MissingValue => {
            eprintln!(
                "--fetch-post requires a value: a post id, a status URL \
                 (https://x.com/<user>/status/<id>), or a comma-separated \
                 list of either."
            );
            std::process::exit(1);
        }
    }

    // #163: `--sync-list` はこのアプリがフォローしているアカウントを､設定
    // された List へミラーする｡既定では dry-run で — 両側を読み､plan を
    // 書いて印字する — `--apply` で書き込みを送り､`--prune` で削除も含める｡
    // 上のどのフラグとも同じく headless である: 両側の読み取りがアカウント
    // 単位で課金されるため､これをタイマーで走らせてはならないと #163 自身の
    // 設計が定めている｡
    if args.iter().any(|arg| arg == "--sync-list") {
        let request = sync::Request {
            apply: args.iter().any(|arg| arg == "--apply"),
            prune: args.iter().any(|arg| arg == "--prune"),
            reread: args.iter().any(|arg| arg == "--reread"),
        };
        std::process::exit(sync::run_cli(&config, &paths, request));
    }

    // ヘッダが見せるのと同じ usage の数字を JSON で印字する (#18)｡読むのは
    // `state_dir` 配下の `usage.json` だけで — ネットワーク呼び出しは無い
    // ので､クレジットが尽きている間を含めていつ走らせても安全である｡
    if std::env::args().any(|arg| arg == "--usage") {
        std::process::exit(usage_only(&config, &paths));
    }

    // #221: `--png <path>` は window を開かずに `--fixture` を描いて PNG へ
    // 書き､そこでプロセスを終える｡画面がロックされていても撮れる唯一の
    // 経路で､`headless-shot` feature の裏にある理由はモジュール doc に｡
    #[cfg(feature = "headless-shot")]
    headless_shot::run_if_asked(&args, &config, &paths);

    let startup = startup_from(&args);

    // `--perf <seconds>`: このプロセス自身の RSS と CPU を測る (`perf.rs`)｡
    let perf = perf::arm(&args, &startup).unwrap_or_else(|message| {
        eprintln!("{message}");
        std::process::exit(1);
    });

    // #49: ここから先､知る価値のあることは stderr だけでなくログファイルへ
    // も出す — Finder から起動した `.app` では stderr がどこにも行かないので
    // (#40, #45)､それが唯一の記録になる｡
    log::init(&paths, config.log_level);
    log::info(&startup_banner(
        env!("CARGO_PKG_VERSION"),
        env!("TWIGPUI_GIT_HASH"),
    ));

    // #95: ツールバーが描くアイコン｡gpui は `svg()` のパスをこれを通して
    // 解決するので､これが無いとどのアイコンも何も描かれない｡
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            register_key_bindings(cx);
            // #99: メニューバーと､その裏にあってウィンドウが持てない唯一の
            // アクション｡メニュー項目はフォーカスのあるウィンドウへ dispatch
            // するので Reload/New Post/Submit Post は timeline 自身のハンドラ
            // へ届く｡だが quit はウィンドウが一つもフォーカスされていなくても
            // 働かねばならず､それを登録するのが `App::on_action` で､root に
            // 置いたハンドラではそうならない｡どちらもウィンドウが開く前に走る:
            // 下でウィンドウを開けそこねたアプリにも､メニューバーはある｡
            cx.on_action(|_: &menu::Quit, cx| cx.quit());
            // #282: まだどの source も無い — `TimelineView::refresh_source_menu`
            // が起動の終わりに実際の中身で作り直す｡
            cx.set_menus(menu::menus(Vec::new(), menu::Checks::default()));
            // #139: 最後のウィンドウを閉じるとアプリが終わる｡gpui は独自に
            // プロセスを生かし続ける — もう一枚ウィンドウを頼めるアプリには
            // 正しいが､このアプリには誤りで､`cmd-w` は画面に何も無いまま
            // プロセスを走らせ､`cmd-q` だけがそこへ届く状態を残していた｡
            // 決め打ちせず数えているので､二枚目のウィンドウがあっても最後の
            // 一枚が出るまでは終わらない｡
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            // #211: 前回閉じたときの矩形｡記憶が無ければ (fixture では常に)
            // 既定の大きさで中央に開く｡
            let bounds = window_state::initial_bounds(&paths, &startup, cx);
            // #169: タイトルがどのインストールかを名乗るので､開発用の
            // ウィンドウと本物がウィンドウ一覧で見分けられる — そして
            // スクリーンショットをタイトルで狙える｡`Profile::current()` を
            // 直に呼ばず `paths` から読むので､タイトルが一方のプロファイル
            // を名乗りながら読んでいるファイルはもう一方､とはなり得ない｡
            let title = paths.profile().window_title();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            let opened = cx.open_window(options, |window, cx| {
                let timeline =
                    cx.new(|cx| ui::TimelineView::new(config, paths, startup, window, cx));
                // #38: gpui-component のウィジェットはウィンドウの root を
                // 遡り､そこに `Root` があることを期待する — テキスト入力は
                // 最初の render でそれを尋ね､root view が他の何かなら
                // `Root::read` はそのまま panic する｡timeline を直に root に
                // すると､起動時にアプリが落ちた｡
                cx.new(|cx| gpui_component::Root::new(timeline, window, cx))
            });
            // gpui 0.3.0 の `open_window` は `Task` を返し､window はこの
            // クロージャを抜けた後に開く｡開いた後でしか意味の無い 2 つ
            // (前面へ出す､計測を始める) は結果を待ってから行う｡
            cx.spawn(async move |cx| match opened.await {
                Ok(_) => cx.update(|cx| {
                    cx.activate(true);
                    perf::start(cx, perf);
                }),
                Err(error) => {
                    log::error(&format!("could not open the window: {error:#}"));
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}

/// #146: `--fixture <path>` はアカウントではなくファイルからウィンドウを
/// 埋める｡ウィンドウが開く前に解決するので､fixture が無かったり壊れていたり
/// したときは､説明の無い空のウィンドウとしてではなく､打ち込んだ端末の上で
/// 失敗する｡
fn startup_from(args: &[String]) -> ui::Startup {
    match fetch_post_arg(args, "--fixture") {
        FetchPostArg::Absent => ui::Startup::Live,
        FetchPostArg::Value(path) => match fixture::load(std::path::Path::new(path)) {
            Ok(loaded) => ui::Startup::Fixture(Box::new(loaded)),
            Err(error) => {
                eprintln!("--fixture: {error:#}");
                std::process::exit(1);
            }
        },
        FetchPostArg::MissingValue => {
            eprintln!("--fixture requires a path to a fixture JSON file.");
            std::process::exit(1);
        }
    }
}

/// ウィンドウが一枚も存在しないうちに登録するキーバインド (#38, #58, #188, #282)｡
///
/// #38: gpui-component のグローバルなキーバインド､テーマ､その他 App 単位の
/// 状態を登録する (それ自身の `init` の doc を見よ) — そのウィジェット
/// (composer のテキスト入力) を構築できるようになる前に､一度だけ必要である｡
///
/// #58/#188/#282 は同じ理由でその隣に並ぶ: twigpui 自身のキーバインドも､
/// 写真の viewer や compose window のキーバインドも､それらへ dispatch する
/// ウィンドウが存在する前に一度だけ登録する｡
fn register_key_bindings(cx: &mut gpui::App) {
    gpui_component::init(cx);
    menu::init(cx);
    ui::image_viewer::init(cx);
    ui::compose_window::init(cx);
}

/// ログの 1 行目 (#231)｡`starting twigpui 0.1.0 (abc1234)`｡
///
/// version だけでは足りない｡`0.1.0` は当分動かないし､`.app` は
/// `scripts/build-app-bundle.sh` で組み直され､手元には worktree が何本も
/// 並ぶ｡どのビルドのログを読んでいるかを決めるのは commit のほうだ｡
///
/// `hash` は `build.rs` が埋める｡git が使えなければ `unknown`､追跡中の
/// ファイルに未コミットの差分があれば `abc1234-dirty` になる｡
fn startup_banner(version: &str, hash: &str) -> String {
    format!("starting twigpui {version} ({hash})")
}

/// 致命的な起動エラーを stderr へ､そして — stderr を読む端末が付いて
/// いないときは — ネイティブのアラートダイアログとしても報告する｡
///
/// `cargo run` には素の `eprintln!` で足りるが､Finder/Spotlight/Dock から
/// 起動した `.app` (#40) には端末が無い: stderr は誰の目にも触れない先へ
/// 行くので､そうでなければプロセスは目に見える症状も無く消える｡それこそ
/// #40 が挙げる「説明の無い空白ウィンドウ」の失敗である｡`gpui` のウィンドウ
/// ではなく `osascript` を使うのは､これが `gpui_platform::application()` の *前* に
/// 走るからだ — `gpui` のアラートを吊るす window server への接続はまだ無い
/// が､`osascript` は普通の macOS アプリであること以上をこのプロセスに
/// 求めない｡
///
/// メッセージは常に `config.toml` の在り処を名指しする｡最も多い原因
/// (認証情報が何も設定されていない) に対する具体的な直し方がそれだから
/// である — README の "Setup" と "`config.toml`" の節を見よ｡
fn report_startup_error(message: &str) {
    let config_hint = paths::Paths::from_env().map_or_else(
        |_| "~/.config/twigpui/config.toml".to_string(),
        |paths| paths.settings_file().display().to_string(),
    );
    let full_message = format!(
        "twigpui could not start: {message} Configuration lives in \
         {config_hint} (non-secret settings, e.g. oauth_client_id) or the \
         X_OAUTH_CLIENT_ID environment variable — see the \
         README's Setup section."
    );
    eprintln!("configuration error: {full_message}");

    if std::io::stderr().is_terminal() {
        // 端末が付いている (`cargo run` やバイナリ直起動) — 上の eprintln!
        // は既に見えているので､その上にダイアログを重ねてもノイズにしか
        // ならない｡
        return;
    }

    let script = format!(
        "display alert \"twigpui\" message {} as critical",
        applescript_quote(&full_message)
    );
    // best-effort: `osascript` 自体が無かったり失敗したりしたら､エラーを
    // 表に出すためにこのプロセスができることはもう無い｡それでも､出せない
    // ダイアログを待ってぶら下がるのではなく､非ゼロで終了せねばならない｡
    let _ = std::process::Command::new("osascript")
        .arg("-e")
        .arg(script)
        .status();
}

/// `text` を二重引用符で囲む `AppleScript` の文字列リテラル用に escape する｡
/// `AppleScript` に `\n` の escape は無く､文字列リテラル内の生の改行は構文
/// エラーになるので､埋め込まれた改行は escape せずスペースへ潰す｡
fn applescript_quote(text: &str) -> String {
    let flattened = text.replace(['\n', '\r'], " ");
    let escaped = flattened.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// ウィンドウが起動時にするのと同じやり方でトークンを解決する｡ただし
/// ブラウザは決して開かない — `--fetch-only` は headless に走らせるための
/// もので､例えば認証情報がまだ有効かを確かめるスクリプトの中で使う｡
///
/// ウィンドウを開くのと違い､これは常に最低一回の API リクエストを費やす:
/// README に言うそのすべての眼目は認証情報と接続性が実際に働くことを確かめ
/// ることで､キャッシュだけの描画では検証できない｡それでも素の取得ではなく
/// `cache::reload` を通すので､user id がキャッシュにあれば二回でなく一回の
/// リクエストで済み､増分の `since_id` がレスポンスを小さく保つ — どちらが
/// 起きたかは下の eprintln! を見よ｡
fn fetch_only(config: &config::Config, paths: &paths::Paths) -> i32 {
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
        // #33: 今や認証情報を得る道はサインインだけで､それにはブラウザが
        // 要る — headless な実行が開いてよいものではない｡
        eprintln!(
            "no signed-in session is available. Run twigpui without --fetch-only and click \
             \"Sign in with X\" once; this flag reuses the session that leaves behind."
        );
        return 1;
    };

    let client = x_api::XClient::renewing(credential.session);
    match cache::reload(
        paths,
        &client,
        &config.target_username,
        config.max_results,
        oauth::unix_now(),
    ) {
        Ok(cache::Reloaded {
            items,
            user_id_cache_hit,
        }) => {
            eprintln!(
                "cache: user id {} ({} request{} spent)",
                if user_id_cache_hit {
                    "cache hit"
                } else {
                    "cache miss, resolved via the API"
                },
                if user_id_cache_hit { 1 } else { 2 },
                if user_id_cache_hit { "" } else { "s" }
            );
            println!("{} post(s) from @{}", items.len(), config.target_username);
            for item in &items {
                println!(
                    "\n[{}] {} (@{})\n{}",
                    item.created_at.as_deref().unwrap_or("-"),
                    item.author_name,
                    item.author_username,
                    item.text
                );
            }
            0
        }
        Err(error) => {
            eprintln!("fetch failed: {error:#}");
            1
        }
    }
}

/// argv の中に `--fetch-post` (#42) を探した結果が着地しうる三つの状態:
/// フラグが現れなかった､現れたが後ろに何も無かった — 例えば
/// `twigpui --fetch-post` が最後の引数だった場合 — あるいは値を伴って現れた｡
/// `Option<Option<&str>>` ではなく名前付きの enum にしてある: clippy 自身の
/// `option_option` lint が入れ子の形を拒むのは､まさに三つの状態は `None` /
/// `Some(None)` / `Some(Some(_))` よりも三つの variant として読むほうが
/// 分かりやすいからだ｡
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchPostArg<'a> {
    Absent,
    MissingValue,
    Value(&'a str),
}

/// `args` の中に `flag` を見つけ､その後ろに続くものを [`FetchPostArg`] と
/// して分類する｡フラグ名について総称にしてあるのは､`--fetch-post` という
/// リテラルの文字列に依存せずテストが動かせるようにするためだけで､この
/// クレートの他のどこも別のフラグでは呼ばない｡
fn fetch_post_arg<'a>(args: &'a [String], flag: &str) -> FetchPostArg<'a> {
    let Some(index) = args.iter().position(|arg| arg == flag) else {
        return FetchPostArg::Absent;
    };
    // `saturating_add` (#47): argv が `usize::MAX` の長さになることはあり
    // 得ないが､saturating の形にしておけば､それは overflow ではなく何も
    // 見つからない参照になる｡
    match args.get(index.saturating_add(1)) {
        Some(value) => FetchPostArg::Value(value.as_str()),
        None => FetchPostArg::MissingValue,
    }
}

/// `usage::build_report` の数字を JSON で stdout へ印字する (#162､#18 の
/// 後継) — そもそも resource 数を `state_dir` の下に永続化する狙いは､
/// 外部のツールがウィンドウを開かずにヘッダが見せるのと同じ数字を読める
/// ことにある｡独自のテキスト形式ではなく JSON なのは､このプロジェクトが
/// 永続化する他のすべてで既に `serde_json` に依存しているからで､機械が
/// 読む消費者には scrape せねばならない形式ではなく parse できる構造が
/// 要るからだ｡
fn usage_only(config: &config::Config, paths: &paths::Paths) -> i32 {
    let entries = match usage::load_all(paths) {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!("could not read usage data: {error:#}");
            return 1;
        }
    };

    let report = usage::build_report(
        &entries,
        oauth::unix_now(),
        config.post_resource_price,
        config.daily_post_budget,
    );

    match serde_json::to_string_pretty(&report) {
        Ok(json) => {
            println!("{json}");
            0
        }
        Err(error) => {
            eprintln!("could not serialize the usage report: {error:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- #231: 起動ログの 1 行目 ---

    #[test]
    fn the_startup_banner_names_the_version_and_the_commit() {
        assert_eq!(
            startup_banner("0.1.0", "abc1234"),
            "starting twigpui 0.1.0 (abc1234)"
        );
    }

    #[test]
    fn a_dirty_tree_and_a_missing_git_both_still_read_as_one_line() {
        // `build.rs` が出しうる残り 2 つ｡どちらも括弧の中に収まる｡
        assert_eq!(
            startup_banner("0.1.0", "abc1234-dirty"),
            "starting twigpui 0.1.0 (abc1234-dirty)"
        );
        assert_eq!(
            startup_banner("0.1.0", "unknown"),
            "starting twigpui 0.1.0 (unknown)"
        );
    }

    #[test]
    fn the_banner_carries_the_hash_this_build_was_stamped_with() {
        // `env!` なので埋め忘れはコンパイルエラーになる｡ここが見るのは
        // 中身が実際に届いているか — `build.rs` が空文字列を出しても
        // `env!` は通ってしまう｡
        let hash = env!("TWIGPUI_GIT_HASH");
        assert!(!hash.is_empty(), "build.rs stamped an empty hash");
        assert!(
            startup_banner(env!("CARGO_PKG_VERSION"), hash).ends_with(&format!("({hash})")),
            "the banner should end with the stamped hash"
        );
    }

    #[test]
    fn applescript_quote_escapes_backslashes_and_quotes() {
        assert_eq!(
            applescript_quote(r#"say "hi" \ bye"#),
            r#""say \"hi\" \\ bye""#
        );
    }

    #[test]
    fn applescript_quote_flattens_embedded_newlines() {
        assert_eq!(
            applescript_quote("line one\nline two"),
            "\"line one line two\""
        );
    }

    // --- #42: --fetch-post の引数の parse ---

    #[test]
    fn fetch_post_arg_is_absent_when_the_flag_is_absent() {
        let args: Vec<String> = ["twigpui", "--fetch-only"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(fetch_post_arg(&args, "--fetch-post"), FetchPostArg::Absent);
    }

    #[test]
    fn fetch_post_arg_is_missing_value_when_the_flag_has_no_value() {
        let args: Vec<String> = ["twigpui", "--fetch-post"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            fetch_post_arg(&args, "--fetch-post"),
            FetchPostArg::MissingValue
        );
    }

    #[test]
    fn fetch_post_arg_returns_the_following_argument() {
        let args: Vec<String> = ["twigpui", "--fetch-post", "123,456"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            fetch_post_arg(&args, "--fetch-post"),
            FetchPostArg::Value("123,456")
        );
    }
}
