//! post の写真を開く別ウィンドウ (#188)｡
//!
//! サムネイルはクリックしてもブラウザへ飛ばす先しか持っていなかった｡
//! X のページを開くのは､画像を見たいだけの読み手には遠回りになる｡ここは
//! 手元に落ちている画像をそのまま出すだけのウィンドウで､`←` / `→` で
//! 同じ post の写真のあいだを動く｡
//!
//! 行のサムネイルは小さい variant (#305) なので､viewer は原寸を別に持つ｡
//! 写真を見せるたび (開いたとき､`←` / `→` で移ったとき) に
//! `TimelineView::fetch_photo` で原寸の取得を始めさせ､[`FullSizePhotos`] を
//! 毎 render で読む｡取得の持ち主は timeline のままで､viewer は結果を読む
//! だけ｡開いた後に画像が届いても描き直る｡

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui::{
    App, Bounds, Context, Entity, FocusHandle, ObjectFit, Pixels, SharedString, Size, Subscription,
    Task, TitlebarOptions, Window, WindowBounds, WindowOptions, div, img, prelude::*, px, rgb,
    size,
};

use super::TimelineView;
use super::render::Addressable as _;
use crate::log;
use crate::menu::CloseWindow;
use crate::profile::Profile;
use crate::theme::{self, Theme};
use crate::x_api::PostMedia;

gpui::actions!(
    image_viewer,
    [
        /// 同じ post の次の写真を見せる (#188)｡`→` に割り当て｡
        NextPhoto,
        /// 同じ post の前の写真を見せる (#188)｡`←` に割り当て｡
        PreviousPhoto,
    ]
);

/// viewer の root 要素が担うキーコンテキスト (#188)｡
///
/// 裸のキー (`←` / `→`) を bind するので､timeline の [`crate::menu::KEY_CONTEXT`]
/// とは別にしてある｡timeline 側で `→` が発火すると､composer に文字を打って
/// いる読み手の下でウィンドウが動くことになる｡
const KEY_CONTEXT: &str = "ImageViewer";

/// 画面か写真の寸法が分からないときに開く大きさ (#188)｡
const FALLBACK_WIDTH: f32 = 800.0;

/// [`FALLBACK_WIDTH`] の対｡
const FALLBACK_HEIGHT: f32 = 600.0;

/// 写真に使ってよい画面の割合 (#188)｡原寸のまま開くと写真が画面より大きい
/// ときにタイトルバーごと外へ出るので､余白を残す｡
const SCREEN_FRACTION: f32 = 0.9;

/// 画像を出せないときの文言 (#188)｡取りそこねたときと､timeline がもう
/// 無いときの両方で使う — 読み手にとってはどちらも同じこと｡
const UNAVAILABLE: &str = "Could not load this image";

/// viewer のキーバインドを登録する (#188)｡`main` が `menu::init` の隣で
/// 一度だけ呼ぶ — これらへ dispatch するウィンドウが存在する前に｡
///
/// [`crate::menu::ALL_SHORTCUTS`] には入れない｡あれはメニューバーに出る
/// ショートカットの一覧で､裸のキーを禁じている (timeline の文脈では正しい)｡
/// ここの `←` / `→` はメニューには出ないし､[`KEY_CONTEXT`] の中でしか
/// 生きていない｡
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("right", NextPhoto, Some(KEY_CONTEXT)),
        gpui::KeyBinding::new("left", PreviousPhoto, Some(KEY_CONTEXT)),
        // 閉じ方は timeline と同じアクションを使う (#188)｡`cmd-w` に加えて
        // `escape` も受けるのは､これが読むためだけに開いた覆いだから｡
        gpui::KeyBinding::new("cmd-w", CloseWindow, Some(KEY_CONTEXT)),
        gpui::KeyBinding::new("escape", CloseWindow, Some(KEY_CONTEXT)),
    ]);
}

/// `photos[index]` から開く｡photos が空なら何もしない (#188)｡
///
/// ウィンドウを開けなかったことは記録するだけで､呼び出し元へは返さない｡
/// 写真を出せなかったのは timeline が読めなくなる理由ではない｡
///
/// `timeline` を借りるだけなのは､viewer が持つのが弱い handle だから
/// ([`ImageViewer::timeline`])｡
pub(in crate::ui) fn open(
    timeline: &Entity<TimelineView>,
    photos: Vec<PostMedia>,
    index: usize,
    cx: &mut App,
) {
    let Some(photo) = photos.get(index) else {
        return;
    };
    let display = cx.primary_display().map(|display| display.bounds().size);
    let bounds = Bounds::centered(None, initial_size(Some(photo), display), cx);
    let mut options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };

    // `defer` で今の update を抜けてから開く (#188)｡`open` はサムネイルの
    // クリックハンドラから呼ばれ､そのあいだ `TimelineView` は lease に
    // 出ている｡`open_window` はその場で 1 フレーム描き､viewer の render は
    // timeline を読むので､ここで開くと "cannot read TimelineView while it is
    // already being updated" で落ちる｡title の解決も同じ理由でここへ移す —
    // `timeline.read(cx)` を `open` の本体で呼ぶと同じ panic を踏む｡
    let timeline = timeline.clone();
    cx.defer(move |cx| {
        // URL もパスもクエリも出さない (#188)｡タイトルバーは肩越しに一番
        // 読まれるところで､そこに出して得るものが無い｡`Profile::current()`
        // を直に呼ばず `timeline` の `paths` から読むので (`main.rs` の
        // window title と同じ理由)､タイトルが一方の profile を名乗りながら
        // 読んでいるファイルはもう一方､とはなり得ない｡
        let profile = timeline.read(cx).paths.profile();
        options.titlebar = Some(TitlebarOptions {
            title: Some(title(profile).into()),
            ..Default::default()
        });
        // root は素の `ImageViewer` (#188)｡`gpui_component::Root` で包むのは
        // そのウィジェットを使うウィンドウだけで､ここは `img` と文字しか
        // 描かない｡
        let opened = cx.open_window(options, move |window, cx| {
            cx.new(|cx| ImageViewer::new(&timeline, photos, index, window, cx))
        });
        cx.spawn(async move |_| {
            if let Err(error) = opened.await {
                log::error(&format!("could not open the image viewer: {error:#}"));
            }
        })
        .detach();
    });
}

/// viewer window の title (#188)｡`profile.rs` の `photo_window_title` を
/// 素通しする以上のことはしない — この 1 段があるおかげで
/// [`open`] が固定文字列へ戻らないことをテストで押さえられる｡
fn title(profile: Profile) -> String {
    profile.photo_window_title()
}

/// 開く大きさ (#188)｡
///
/// 写真の API 寸法を画面の [`SCREEN_FRACTION`] に収まるまで縮める｡拡大は
/// しない — 小さな画像を引き伸ばしたウィンドウは中身より大きいだけ｡
/// 写真の寸法が分からないとき､そして画面の寸法が分からないとき (テストの
/// ハーネスにはディスプレイが無いことがある) は決め打ちの大きさで開く｡
fn initial_size(photo: Option<&PostMedia>, display: Option<Size<Pixels>>) -> Size<Pixels> {
    let fallback = size(px(FALLBACK_WIDTH), px(FALLBACK_HEIGHT));
    let (Some(photo), Some(display)) = (photo, display) else {
        return fallback;
    };
    let (Some(width), Some(height)) = (side(photo.width), side(photo.height)) else {
        return fallback;
    };
    let room_width = f32::from(display.width) * SCREEN_FRACTION;
    let room_height = f32::from(display.height) * SCREEN_FRACTION;
    let scale = (room_width / width).min(room_height / height).min(1.0);
    size(px(width * scale), px(height * scale))
}

/// 写真の 1 辺｡0 は寸法を知らないのと同じに扱う｡
///
/// `u32` から `f32` への cast は精度を落とすので通らない｡X の画像は `u16` に
/// 収まるのでそちらを経由する ([`super::render::media_aspect`] と同じ)｡
fn side(pixels: Option<u32>) -> Option<f32> {
    let pixels = pixels.filter(|&pixels| pixels > 0)?;
    Some(f32::from(u16::try_from(pixels).unwrap_or(u16::MAX)))
}

/// viewer が見せる原寸の写真 (#305)｡持ち主は `TimelineView` で､
/// `fetch_photo` が埋め､`prune_images` が 500 件の窓から外れた URL を刈る｡
///
/// 鍵は `media_paths` と同じ media の URL｡行のサムネイルは小さい variant
/// なので別に持つ｡viewer が見せた写真だけがここに入る｡
#[derive(Default)]
pub(in crate::ui) struct FullSizePhotos {
    /// 取れた原寸のファイル｡
    pub(in crate::ui) paths: HashMap<String, PathBuf>,
    /// 取得が失敗した URL｡`media_failed` の原寸版で､無いと viewer は
    /// 「取れなかった」と「まだ届いていない」を言い分けられない｡
    pub(in crate::ui) failed: HashSet<String>,
    /// 進行中の取得｡URL ごとに 1 つで､同じ写真を二重に取りにいかない｡
    pub(in crate::ui) fetches: HashMap<String, Task<()>>,
    /// 開いている viewer (#303)｡弱い handle なので､閉じた viewer は
    /// [`Self::held_by_viewers`] が次に呼ばれたときに外れる｡
    viewers: Vec<gpui::WeakEntity<ImageViewer>>,
}

impl FullSizePhotos {
    /// 開いている viewer が持つ写真の URL (#303)｡
    ///
    /// `prune_images` はこれを 500 件の窓の外でも残す｡刈ると､viewer を
    /// 開いたまま post が窓から流れ出たときに写真が "Loading…" へ戻る｡
    /// viewer を閉じた後は､timeline が次に変わったときの刈り取りで消える｡
    pub(in crate::ui) fn held_by_viewers(&mut self, cx: &App) -> HashSet<String> {
        self.viewers.retain(|viewer| viewer.upgrade().is_some());
        self.viewers
            .iter()
            .filter_map(gpui::WeakEntity::upgrade)
            .flat_map(|viewer| {
                viewer
                    .read(cx)
                    .photos
                    .iter()
                    .map(|photo| photo.url.clone())
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

/// 1 つの post の写真を 1 枚ずつ見せるウィンドウ (#188)｡
pub(in crate::ui) struct ImageViewer {
    /// `full_size` を毎 render で読む先｡自分では
    /// コピーを持たない — 開いた後に画像が届いても描き直るため｡
    ///
    /// 弱い handle｡強く持つと､timeline のウィンドウを閉じても
    /// `TimelineView` が生き残る｡`auto_refresh` のループが終わるのは entity
    /// が消えたときだけなので (`auto_refresh` の doc)､画面に timeline が
    /// 無いまま課金される取得と `ioreg` の probe が回りつづけることになる｡
    timeline: gpui::WeakEntity<TimelineView>,
    /// この post の写真だけ｡動画とアニメーション GIF は入らない｡
    ///
    /// `pub(super)` は `crate::ui::tests` (Task 3 のクリックテスト) が
    /// クリックの経路そのものから開いた viewer の中身を読むため｡
    pub(super) photos: Vec<PostMedia>,
    /// いま見せている [`Self::photos`] の位置｡[`Self::photos`] と同じ理由で
    /// `pub(super)`｡
    pub(super) index: usize,
    /// 開いた時点の配色｡`Copy` なので写しを持つ — timeline が消えた後も
    /// 描かねばならず､配色は起動時に一度決まったきり変わらない｡
    theme: Theme,
    /// これが無いとフォーカスの経路に viewer が乗らず､[`KEY_CONTEXT`] へ
    /// bind したキーがどれも届かない (#118 が timeline で踏んだのと同じ)｡
    focus_handle: FocusHandle,
    /// timeline が変わったら描き直すための購読｡drop すると届かなくなる
    /// ので､使わなくても持ちつづける｡
    _timeline_changed: Subscription,
}

impl ImageViewer {
    /// 開いた直後の viewer｡フォーカスは最初のフレームから viewer に置く｡
    fn new(
        timeline: &Entity<TimelineView>,
        photos: Vec<PostMedia>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        // `observe` は強い handle を要るので､downgrade する前に張る｡
        let timeline_changed = cx.observe(timeline, |_this, _timeline, cx| cx.notify());
        let this = Self {
            // 一度だけ読む｡配色は起動時に決まったきり変わらないし､timeline が
            // 消えた後も描かねばならない｡`open` が `defer` の中で呼ぶので､
            // ここで読んでも lease には当たらない｡
            theme: timeline.read(cx).theme,
            timeline: timeline.downgrade(),
            photos,
            index,
            focus_handle: cx.focus_handle(),
            _timeline_changed: timeline_changed,
        };
        window.focus(&this.focus_handle, cx);
        this.fetch_current(cx);
        // #303: 開いている間は `prune_images` に写真を刈らせない｡
        let viewer = cx.weak_entity();
        timeline.update(cx, |timeline, _cx| timeline.full_size.viewers.push(viewer));
        this
    }

    /// いま見せている写真｡
    fn current(&self) -> Option<&PostMedia> {
        self.photos.get(self.index)
    }

    /// いま見せている写真の原寸を timeline に取りにいかせる (#305)｡
    fn fetch_current(&self, cx: &mut App) {
        let (Some(photo), Some(timeline)) = (self.current(), self.timeline.upgrade()) else {
            return;
        };
        timeline.update(cx, |timeline, cx| timeline.fetch_photo(&photo.url, cx));
    }

    /// いま見せている写真のファイルと､それを置く timeline の image cache｡
    /// まだ手元に無ければ `None`｡
    fn path(&self, cx: &App) -> Option<(PathBuf, Entity<gpui::RetainAllImageCache>)> {
        let photo = self.current()?;
        let timeline = self.timeline.upgrade()?;
        let timeline = timeline.read(cx);
        let path = timeline.full_size.paths.get(&photo.url).cloned()?;
        Some((path, timeline.image_cache.clone()))
    }

    /// 画像の代わりに出す文言 (#188)｡画像があれば `None`｡
    ///
    /// 取りそこねたものと､まだ着いていないものを言い分ける｡失敗した URL に
    /// 「読み込み中」と出しつづけると､読み手は着かないものを待つことになる｡
    ///
    /// timeline がもう無いとき (そのウィンドウを先に閉じた) も同じ文言に
    /// する｡読み手にとっては同じこと — この画像はもう出せない｡
    fn notice(&self, cx: &App) -> Option<SharedString> {
        let photo = self.current()?;
        let Some(timeline) = self.timeline.upgrade() else {
            return Some(UNAVAILABLE.into());
        };
        let timeline = timeline.read(cx);
        if timeline.full_size.paths.contains_key(&photo.url) {
            return None;
        }
        if timeline.full_size.failed.contains(&photo.url) {
            return Some(UNAVAILABLE.into());
        }
        Some("Loading…".into())
    }

    /// 何枚目を見ているか (`2 / 3`)｡1 枚しか無ければ出さない｡
    fn counter(&self) -> Option<SharedString> {
        let count = self.photos.len();
        (count > 1)
            .then(|| SharedString::from(format!("{} / {count}", self.index.saturating_add(1))))
    }

    /// 次の写真へ｡最後の 1 枚で止まる (#188)｡
    ///
    /// 巻き戻さない: 3 枚目の次が 1 枚目に戻ると､端に着いたことが分からず
    /// 同じ写真をぐるぐる回ることになる｡
    fn show_next(&mut self, cx: &mut Context<'_, Self>) {
        let last = self.photos.len().saturating_sub(1);
        self.show(self.index.saturating_add(1).min(last), cx);
    }

    /// 前の写真へ｡最初の 1 枚で止まる ([`Self::show_next`] の対)｡
    fn show_previous(&mut self, cx: &mut Context<'_, Self>) {
        self.show(self.index.saturating_sub(1), cx);
    }

    /// `index` の写真を見せる｡端で止まったときは何もしない｡
    fn show(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index != self.index {
            self.index = index;
            self.fetch_current(cx);
            cx.notify();
        }
    }
}

impl Render for ImageViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme;
        let body = match self.path(cx) {
            // 幅と高さを両方与えたうえで `Contain` に吸収させる (#256)｡
            // 片方だけだと gpui が画像の縦横比を layout に持ち込み､枠を
            // 突き抜ける｡
            // timeline の窓から外れたときに行のサムネイルと一緒に手放される
            // よう､timeline の cache を共有する｡
            Some((path, cache)) => img(path)
                .image_cache(&cache)
                .addressable("image-viewer-image")
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => div()
                .addressable("image-viewer-notice")
                .text_color(rgb(theme.text_muted))
                .children(self.notice(cx))
                .into_any_element(),
        };

        div()
            .addressable("image-viewer")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &NextPhoto, _window, cx| this.show_next(cx)))
            .on_action(cx.listener(|this, _: &PreviousPhoto, _window, cx| this.show_previous(cx)))
            .on_action(cx.listener(|_this, _: &CloseWindow, window, _cx| {
                // viewer は timeline の手前に開いた 1 枚でしかないので､
                // 閉じてもアプリは終わらない (`main` の `on_window_closed`
                // が残りを数えている)｡
                window.remove_window();
            }))
            .flex()
            .flex_col()
            .size_full()
            .gap_2()
            .p_2()
            .bg(rgb(theme.bg))
            .text_color(rgb(theme.text))
            .text_size(theme::TEXT_BODY)
            .child(
                // 画像を残りの高さいっぱいに置く区画｡`min_h_0` が無いと
                // flex の既定 (`min-height: auto`) が縮むのを止めて､下の
                // カウンタを枠の外へ押し出す｡
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .child(body),
            )
            .children(self.counter().map(|label| {
                div()
                    .addressable("image-viewer-counter")
                    .w_full()
                    .flex()
                    .justify_center()
                    .text_color(rgb(theme.text_muted))
                    .text_size(theme::TEXT_META)
                    .child(label)
            }))
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::TimelineState;
    use crate::ui::tests::{draw_until_parked, fixture_window, fixture_with, laid_out};
    use crate::x_api::PostMedia;

    /// `open` へ渡す 1 枚｡
    fn photo(url: &str, width: u32, height: u32) -> PostMedia {
        PostMedia {
            url: url.to_string(),
            kind: Some("photo".to_string()),
            width: Some(width),
            height: Some(height),
            alt_text: None,
        }
    }

    /// いま開いているウィンドウの数｡
    ///
    /// gpui 0.3.0 の `open_window` は `Task` を返すので､`open` の直後には
    /// まだ window が無い｡数える前に待つ｡
    fn window_count(cx: &mut gpui::TestAppContext) -> usize {
        cx.run_until_parked();
        cx.update(|cx| cx.windows().len())
    }

    /// 開いている viewer のウィンドウ｡timeline の root は
    /// `gpui_component::Root` なので､`downcast` で取り違えることは無い｡
    ///
    /// [`window_count`] と同じ理由で window が開くのを待つ｡ただし
    /// `run_until_parked` では待たない: 原寸の取得 (#305) まで走り終えて
    /// しまい､「開いた直後」を見るテストが "Loading…" を見られなくなる｡
    /// task を 1 つずつ進め､window が現れたところで止める｡
    fn viewer_window(cx: &mut gpui::TestAppContext) -> gpui::WindowHandle<super::ImageViewer> {
        loop {
            let viewer = cx.update(|cx| {
                cx.windows()
                    .into_iter()
                    .find_map(|window| window.downcast::<super::ImageViewer>())
            });
            if let Some(viewer) = viewer {
                return viewer;
            }
            assert!(
                cx.executor().tick(),
                "the viewer window has to be open once every task has run"
            );
        }
    }

    /// viewer がいま見せている写真の位置｡
    fn viewer_index(
        viewer: gpui::WindowHandle<super::ImageViewer>,
        cx: &mut gpui::TestAppContext,
    ) -> usize {
        cx.update(|cx| viewer.read(cx).expect("the viewer is open").index)
    }

    /// viewer が画像の代わりに出している文言｡画像があれば `None`｡
    fn viewer_notice(
        viewer: gpui::WindowHandle<super::ImageViewer>,
        cx: &mut gpui::TestAppContext,
    ) -> Option<gpui::SharedString> {
        cx.update(|cx| viewer.read(cx).expect("the viewer is open").notice(cx))
    }

    /// #188: 写真を開くとウィンドウが 1 枚増える｡渡す写真が無ければ増え
    /// ない — 空のウィンドウは何の役にも立たない｡
    #[gpui::test]
    fn opening_a_photo_adds_a_window(cx: &mut gpui::TestAppContext) {
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        assert_eq!(window_count(cx), 1, "the timeline is the only window");

        cx.update(|cx| super::open(&timeline, Vec::new(), 0, cx));
        assert_eq!(window_count(cx), 1, "no photo means no window");

        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/a.png", 800, 600)], 0, cx);
        });
        assert_eq!(window_count(cx), 2, "a photo opens a window of its own");
    }

    /// #188: `→` / `←` は 1 枚ずつ動き､端で止まる｡巻き戻らないのは､
    /// 3 枚目の次が 1 枚目に戻ると何枚目を見ているのか分からなくなるため｡
    #[gpui::test]
    fn the_arrows_move_between_photos_and_stop_at_the_ends(cx: &mut gpui::TestAppContext) {
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        let photos = vec![
            photo("media/a.png", 800, 600),
            photo("media/b.png", 800, 600),
            photo("media/c.png", 800, 600),
        ];
        cx.update(|cx| super::open(&timeline, photos, 0, cx));
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);
        assert_eq!(viewer_index(viewer, cx), 0, "it opens at the photo clicked");

        for expected in [1, 2, 2] {
            visual.update(|window, cx| window.dispatch_action(Box::new(super::NextPhoto), cx));
            draw_until_parked(&mut visual, cx);
            assert_eq!(
                viewer_index(viewer, cx),
                expected,
                "the right arrow walks forward and stops at the last photo"
            );
        }
        for expected in [1, 0, 0] {
            visual.update(|window, cx| window.dispatch_action(Box::new(super::PreviousPhoto), cx));
            draw_until_parked(&mut visual, cx);
            assert_eq!(
                viewer_index(viewer, cx),
                expected,
                "the left arrow walks back and stops at the first photo"
            );
        }
    }

    /// #188: viewer を閉じても timeline は何も失わない｡`cmd-w` は
    /// timeline のウィンドウでは (それが最後の 1 枚なので) アプリを終える
    /// 鍵で､viewer ではその手前の 1 枚だけを閉じる｡
    #[gpui::test]
    fn closing_the_viewer_leaves_the_timeline_alone(cx: &mut gpui::TestAppContext) {
        let (_window, timeline) = fixture_window(cx, fixture_with(&["2", "1"], &[]));
        let scrolled = cx.update(|cx| f32::from(timeline.read(cx).list_scroll.offset().y));

        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/a.png", 800, 600)], 0, cx);
        });
        assert_eq!(window_count(cx), 2, "the viewer opened");

        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);
        visual.update(|window, cx| window.dispatch_action(Box::new(crate::menu::CloseWindow), cx));
        cx.run_until_parked();

        assert_eq!(window_count(cx), 1, "only the timeline is left");
        cx.update(|cx| {
            let view = timeline.read(cx);
            assert!(
                matches!(view.state, TimelineState::Loaded(_)),
                "the timeline still holds the posts it had"
            );
            let after = f32::from(view.list_scroll.offset().y);
            assert!(
                (after - scrolled).abs() < 1.0,
                "the timeline did not scroll: {after} vs {scrolled}"
            );
        });
    }

    /// #188: 画像はウィンドウからはみ出さない — 横長も縦長も｡
    ///
    /// 幅か高さの片方だけを与えると､gpui が画像の縦横比を layout に持ち込み､
    /// 縦長の画像が枠を突き抜ける (#256 が timeline で踏んだのと同じ罠)｡
    /// `object_fit` のほうは paint の側なので､ここの bounds では動かない｡
    #[gpui::test]
    fn the_photo_stays_inside_the_window(cx: &mut gpui::TestAppContext) {
        let arrived = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.png");
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        cx.update(|cx| {
            timeline.update(cx, |view, _cx| {
                view.full_size
                    .paths
                    .insert("media/wide.png".to_string(), arrived.clone());
                view.full_size
                    .paths
                    .insert("media/tall.png".to_string(), arrived.clone());
            });
        });
        let photos = vec![
            photo("media/wide.png", 1600, 400),
            photo("media/tall.png", 400, 1600),
        ];
        cx.update(|cx| super::open(&timeline, photos, 0, cx));
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);

        // 2 回描く: 1 回目が画像のデコードを background に頼み､2 回目で
        // gpui が画像の縦横比を layout に持ち込む (#256 の `a_lone_photo_…`
        // と同じ理由)｡
        for _ in 0..2 {
            draw_until_parked(&mut visual, cx);
        }
        assert_photo_fits(&mut visual, "a landscape photo");

        visual.update(|window, cx| window.dispatch_action(Box::new(super::NextPhoto), cx));
        for _ in 0..2 {
            draw_until_parked(&mut visual, cx);
        }
        assert_photo_fits(&mut visual, "a portrait photo");
    }

    /// 画像が viewer の枠に収まっていること｡`what` は失敗の文言に混ぜる｡
    fn assert_photo_fits(visual: &mut gpui::VisualTestContext, what: &str) {
        let root = laid_out(visual, "image-viewer");
        let image = laid_out(visual, "image-viewer-image");
        // layout の丸めのぶんだけ緩める｡
        let slack = 1.0;
        assert!(
            f32::from(image.left()) >= f32::from(root.left()) - slack
                && f32::from(image.right()) <= f32::from(root.right()) + slack
                && f32::from(image.top()) >= f32::from(root.top()) - slack
                && f32::from(image.bottom()) <= f32::from(root.bottom()) + slack,
            "{what} stays inside the window: {image:?} in {root:?}"
        );
    }

    /// #188: 画像がまだ無いときは､なぜ無いのかを出す｡取りそこねたものは
    /// 待っても着かないので､「読み込み中」と言い続けてはいけない｡
    ///
    /// 見るのは原寸の側 (#305)｡`media/waiting.png` はディスクに無いので､
    /// 取得が走り終われば失敗になる｡「読み込み中」はその前に見る｡
    #[gpui::test]
    fn a_photo_without_a_file_says_why(cx: &mut gpui::TestAppContext) {
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        cx.update(|cx| {
            timeline.update(cx, |view, _cx| {
                view.full_size.failed.insert("media/failed.png".to_string());
            });
        });
        let photos = vec![
            photo("media/failed.png", 800, 600),
            photo("media/waiting.png", 800, 600),
        ];
        cx.update(|cx| super::open(&timeline, photos, 0, cx));
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);

        assert!(
            visual.debug_bounds("image-viewer-notice").is_some(),
            "a photo that failed shows a notice instead of an image"
        );
        assert_eq!(
            viewer_notice(viewer, cx),
            Some("Could not load this image".into()),
            "a url whose full-size fetch failed says the download failed"
        );

        visual.update(|window, cx| window.dispatch_action(Box::new(super::NextPhoto), cx));
        assert_eq!(
            viewer_notice(viewer, cx),
            Some("Loading…".into()),
            "a url in neither set is still on its way"
        );
        draw_until_parked(&mut visual, cx);
        assert!(
            visual.debug_bounds("image-viewer-notice").is_some(),
            "a photo that has not arrived shows a notice too"
        );
        assert_eq!(
            viewer_notice(viewer, cx),
            Some("Could not load this image".into()),
            "a full-size fetch that found nothing ends as a failure, not an endless wait"
        );
    }

    /// #305: viewer は開いた写真の原寸を取りにいく｡行のサムネイルは小さい
    /// variant なので､それを流用すると拡大してぼやける｡
    #[gpui::test]
    fn opening_a_photo_fetches_it_at_full_size(cx: &mut gpui::TestAppContext) {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.png");
        let url = file.to_string_lossy().into_owned();
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));

        cx.update(|cx| super::open(&timeline, vec![photo(&url, 800, 600)], 0, cx));
        let viewer = viewer_window(cx);
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(
                timeline.read(cx).full_size.paths.get(&url),
                Some(&file),
                "the photo opened in the viewer is fetched at full size"
            );
        });
        assert_eq!(viewer_notice(viewer, cx), None, "and the viewer shows it");
    }

    /// #305: 原寸を取るのは見せた写真だけ｡`→` で移った先はそのとき取る｡
    /// 開かれない写真の原寸まで落とすと､ダウンロードとディスクが倍になる｡
    #[gpui::test]
    fn moving_to_another_photo_fetches_that_one(cx: &mut gpui::TestAppContext) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let first = root
            .join("assets/AppIcon.png")
            .to_string_lossy()
            .into_owned();
        let second = root
            .join("assets/../assets/AppIcon.png")
            .to_string_lossy()
            .into_owned();
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        let photos = vec![photo(&first, 800, 600), photo(&second, 800, 600)];
        cx.update(|cx| super::open(&timeline, photos, 0, cx));
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);
        cx.update(|cx| {
            let view = timeline.read(cx);
            assert!(
                view.full_size.paths.contains_key(&first),
                "the opened photo"
            );
            assert!(
                !view.full_size.paths.contains_key(&second),
                "a photo not yet shown is not fetched"
            );
        });

        visual.update(|window, cx| window.dispatch_action(Box::new(super::NextPhoto), cx));
        draw_until_parked(&mut visual, cx);
        cx.update(|cx| {
            assert!(
                timeline.read(cx).full_size.paths.contains_key(&second),
                "moving to the next photo fetches it"
            );
        });
    }

    /// #305: 行のサムネイルが手元にあっても､viewer は原寸が届くまで
    /// "Loading…" を出す｡小さい variant を viewer の大きさへ引き伸ばさない｡
    #[gpui::test]
    fn the_viewer_does_not_show_the_thumbnail(cx: &mut gpui::TestAppContext) {
        let thumbnail = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.png");
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        cx.update(|cx| {
            timeline.update(cx, |view, _cx| {
                view.media_paths
                    .insert("media/small.png".to_string(), thumbnail);
            });
        });

        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/small.png", 800, 600)], 0, cx);
        });
        let viewer = viewer_window(cx);

        assert_eq!(
            viewer_notice(viewer, cx),
            Some("Loading…".into()),
            "only the thumbnail is here, so the full size is still on its way"
        );
    }

    /// #188: 開く大きさ｡API の寸法があれば画面に収まるまで縮め､無ければ
    /// (画面が分からないときも) 決め打ちの大きさで開く｡
    #[test]
    fn the_window_opens_at_a_size_that_fits_the_screen() {
        let wide = photo("media/wide.png", 1600, 400);
        let display = gpui::size(gpui::px(1000.0), gpui::px(1000.0));
        let fitted = super::initial_size(Some(&wide), Some(display));
        assert!(
            (f32::from(fitted.width) - 900.0).abs() < 1.0
                && (f32::from(fitted.height) - 225.0).abs() < 1.0,
            "a photo wider than the screen shrinks and keeps its aspect: {fitted:?}"
        );

        let small = photo("media/small.png", 320, 240);
        let kept = super::initial_size(Some(&small), Some(display));
        assert!(
            (f32::from(kept.width) - 320.0).abs() < 1.0
                && (f32::from(kept.height) - 240.0).abs() < 1.0,
            "a photo that already fits opens at its own size: {kept:?}"
        );

        let sizeless = PostMedia {
            width: None,
            height: None,
            ..photo("media/unknown.png", 0, 0)
        };
        for (photo, display, what) in [
            (Some(&sizeless), Some(display), "a photo without a size"),
            (Some(&wide), None, "a screen we cannot measure"),
            (None, Some(display), "no photo at all"),
        ] {
            let fallback = super::initial_size(photo, display);
            assert!(
                (f32::from(fallback.width) - 800.0).abs() < 1.0
                    && (f32::from(fallback.height) - 600.0).abs() < 1.0,
                "{what} falls back to 800x600: {fallback:?}"
            );
        }
    }

    /// #188: サムネイルをクリックした本物の経路が viewer を開く｡
    ///
    /// `open` を直に呼ぶテストでは足りない｡クリックハンドラの中では
    /// `TimelineView` が lease に出ていて､`open_window` はその場で 1 フレーム
    /// 描く — viewer の render は timeline を読むので､`open` が `cx.defer` を
    /// 挟まないと `cannot read TimelineView while it is already being updated`
    /// で落ちる｡実際にそれを踏んだので､経路ごと押さえる｡
    ///
    /// クリックの振り分けそのもの (どの `kind` がどちらへ行くか) は Task 3 の
    /// `media_click_target` が引き受ける｡
    #[gpui::test]
    fn clicking_a_thumbnail_opens_the_viewer(cx: &mut gpui::TestAppContext) {
        use crate::ui::tests::item_with_media;
        let fixture = crate::fixture::Fixture {
            items: vec![item_with_media("1", &[("media/a.png", 800, 600)])],
            ..fixture_with(&[], &[])
        };
        let (window, _timeline) = fixture_window(cx, fixture);
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        draw_until_parked(&mut visual, cx);
        let cell = laid_out(&mut visual, "media-media/a.png");
        visual.simulate_click(cell.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            window_count(cx),
            2,
            "the click opened the viewer without panicking"
        );
    }

    /// #188: viewer は timeline を生かし続けない｡
    ///
    /// 強い handle を持つと､timeline のウィンドウを閉じても viewer が
    /// `TimelineView` を握ったままになる｡`auto_refresh` のループは entity が
    /// 消えたときにしか終わらないので (`auto_refresh.rs` の doc)､画面に
    /// timeline が無いまま課金される取得と `ioreg` の probe が回りつづける｡
    #[gpui::test]
    fn the_viewer_does_not_keep_the_timeline_alive(cx: &mut gpui::TestAppContext) {
        let (window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        let weak = timeline.downgrade();
        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/a.png", 800, 600)], 0, cx);
        });
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);

        // timeline のウィンドウを閉じ､テストが持っている handle も手放す｡
        drop(timeline);
        let mut behind = gpui::VisualTestContext::from_window(window.into(), cx);
        behind.update(|window, _cx| window.remove_window());
        cx.run_until_parked();

        assert!(
            cx.update(|_cx| weak.upgrade().is_none()),
            "the viewer must not be the last thing holding the timeline alive"
        );
        assert_eq!(window_count(cx), 1, "the viewer itself stays open");

        // timeline を失った viewer も描けねばならない｡
        draw_until_parked(&mut visual, cx);
        assert!(
            visual.debug_bounds("image-viewer-notice").is_some(),
            "with no timeline to read, the viewer says so instead of panicking"
        );
    }

    /// #303: viewer を開いたまま post が 500 件の窓から外れても､写真は
    /// "Loading…" へ戻らない｡閉じた後は次の刈り取りで消える｡
    #[gpui::test]
    fn a_photo_stays_while_its_viewer_is_open(cx: &mut gpui::TestAppContext) {
        use crate::ui::tests::item_with_media;

        let (window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        let mut behind = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/kept.png", 800, 600)], 0, cx);
        });
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);

        // 原寸が届いた後で､timeline がその post を含まない一覧に変わる｡
        let arrived = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.png");
        let leave_the_window = |cx: &mut gpui::App| {
            timeline.update(cx, |view, cx| {
                view.state =
                    TimelineState::Loaded(vec![item_with_media("2", &[("media/x.png", 100, 100)])]);
                view.refresh_images(cx);
                cx.notify();
            });
        };
        cx.update(|cx| {
            timeline.update(cx, |view, _cx| {
                view.full_size
                    .paths
                    .insert("media/kept.png".to_string(), arrived.clone());
            });
            leave_the_window(cx);
        });
        for _ in 0..2 {
            draw_until_parked(&mut behind, cx);
        }
        assert!(
            cx.update(|cx| timeline
                .read(cx)
                .full_size
                .paths
                .contains_key("media/kept.png")),
            "the open viewer keeps its photo out of the pruning"
        );
        assert_eq!(
            viewer_notice(viewer, cx),
            None,
            "so the viewer still shows the photo"
        );

        // viewer を閉じると､次に timeline が変わったときに刈られる｡
        visual.update(|window, _cx| window.remove_window());
        cx.run_until_parked();
        cx.update(leave_the_window);
        for _ in 0..2 {
            draw_until_parked(&mut behind, cx);
        }
        assert!(
            cx.update(|cx| !timeline
                .read(cx)
                .full_size
                .paths
                .contains_key("media/kept.png")),
            "once the viewer is closed the photo is pruned like any other"
        );
    }

    /// #188: 本物のキーストロークが viewer に届く｡
    ///
    /// `dispatch_action` はハンドラを直に叩くので､キーの綴りが間違って
    /// いても､`window.focus` を忘れていても通ってしまう｡#109 の `cmd-w` で
    /// 一度出荷したのがまさにその不具合なので､`init` を呼んで打つ経路も
    /// 押さえる｡
    #[gpui::test]
    fn the_arrow_and_close_keys_reach_the_viewer(cx: &mut gpui::TestAppContext) {
        cx.update(super::init);
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        let photos = vec![
            photo("media/a.png", 800, 600),
            photo("media/b.png", 800, 600),
        ];
        cx.update(|cx| super::open(&timeline, photos, 0, cx));
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);

        visual.simulate_keystrokes("right");
        draw_until_parked(&mut visual, cx);
        assert_eq!(
            viewer_index(viewer, cx),
            1,
            "the right arrow key moves to the next photo"
        );

        visual.simulate_keystrokes("left");
        draw_until_parked(&mut visual, cx);
        assert_eq!(viewer_index(viewer, cx), 0, "the left arrow key moves back");

        visual.simulate_keystrokes("cmd-w");
        cx.run_until_parked();
        assert_eq!(window_count(cx), 1, "cmd-w closes the viewer");
    }

    /// #188: `escape` も viewer を閉じる｡`cmd-w` と同じ経路 ([`init`] が
    /// 両方を [`super::CloseWindow`] へ bind している) だが､綴りを間違えれば
    /// 別に落ちる｡
    #[gpui::test]
    fn the_escape_key_closes_the_viewer(cx: &mut gpui::TestAppContext) {
        cx.update(super::init);
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/a.png", 800, 600)], 0, cx);
        });
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        draw_until_parked(&mut visual, cx);

        visual.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(window_count(cx), 1, "escape closes the viewer");
    }

    /// #188: viewer window の title は profile を名乗る｡`"Photo"` 固定だと
    /// dev と release を並べて開いたとき見分けが付かず (`profile.rs` の
    /// invariant)､目視確認の `--title` 絞り込みも効かなくなる｡
    #[test]
    fn the_viewer_title_is_built_from_the_profile_not_a_literal() {
        for profile in [
            crate::profile::Profile::Dev,
            crate::profile::Profile::Release,
        ] {
            assert_eq!(super::title(profile), profile.photo_window_title());
        }
    }

    /// #188: 開いた後に届いた画像がそのまま出る｡
    ///
    /// viewer は `full_size` のコピーを持たず `cx.observe` で通知を受ける｡
    /// これが無いと､開くのが速すぎた読み手は着かない "Loading…" を見つづける｡
    #[gpui::test]
    fn a_photo_that_arrives_late_replaces_the_notice(cx: &mut gpui::TestAppContext) {
        let (_window, timeline) = fixture_window(cx, fixture_with(&["1"], &[]));
        cx.update(|cx| {
            super::open(&timeline, vec![photo("media/late.png", 800, 600)], 0, cx);
        });
        let viewer = viewer_window(cx);
        let mut visual = gpui::VisualTestContext::from_window(viewer.into(), cx);
        // `media/late.png` はディスクに無く､原寸の取得 (#305) が走り終わると
        // 失敗になる｡「まだ届いていない」はその前に見る｡
        assert_eq!(
            viewer_notice(viewer, cx),
            Some("Loading…".into()),
            "nothing has arrived yet"
        );
        draw_until_parked(&mut visual, cx);

        let arrived = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/AppIcon.png");
        cx.update(|cx| {
            timeline.update(cx, |view, cx| {
                view.full_size
                    .paths
                    .insert("media/late.png".to_string(), arrived);
                cx.notify();
            });
        });
        for _ in 0..2 {
            draw_until_parked(&mut visual, cx);
        }

        assert_eq!(
            viewer_notice(viewer, cx),
            None,
            "the image that arrived replaces the notice"
        );
        // 文言が消えたことは `notice` の `None` に加えて `debug_bounds` でも
        // 見る｡gpui 0.3.0 は描かれなくなった名前を次のフレームで落とす (#293)｡
        assert!(
            visual.debug_bounds("image-viewer-notice").is_none(),
            "the notice is no longer laid out"
        );
        assert!(
            visual.debug_bounds("image-viewer-image").is_some(),
            "and the image is laid out"
        );
    }
}
