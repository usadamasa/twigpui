//! 自動更新の間隔をウィンドウから選ぶプルダウン｡
//!
//! footer のカウントダウン ("Auto-refresh in 42m") を押すと､その上に選択肢の
//! メニューが重なって開く｡外側を押せば閉じる｡選ぶとその場で効き､次の起動でも残る
//! ([`crate::window_state::WindowState::auto_refresh_interval_seconds`])｡
//!
//! 間隔は支出のつまみなので ([`super::auto_refresh`] のモジュール doc)､
//! どの選択肢も 1 時間あたりの最大額を並べて出す｡1 日の上限
//! (`daily_post_budget`) は間隔を変えても動かない｡

use gpui::{AnyElement, Context, FontWeight, Pixels, div, prelude::*, px, rgb, rgba, svg};
use serde::{Deserialize, Serialize};

use super::render::Addressable;
use super::{ReloadNotice, TimelineView, countdown, oauth};
use crate::{assets, theme, usage};

/// 並べる間隔 (秒)｡
const CHOICES: [u32; 5] = [180, 600, 1_800, 3_600, 10_800];

/// メニューの幅｡"30 minutes" と "up to $12.00/h" が 1 行に収まる｡
const MENU_WIDTH: Pixels = px(210.);

/// チェックマークの列の幅｡選ばれていない行も同じだけ空けて字を揃える｡
const CHECK_WIDTH: Pixels = px(14.);

/// プルダウンの記号の大きさ｡11px の文字の隣なので `ICON_SIZE` より小さい｡
const CHEVRON_SIZE: Pixels = px(10.);

/// 間隔のメニューが開いているか｡
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub(crate) enum IntervalPicker {
    #[default]
    Closed,
    Open,
}

impl IntervalPicker {
    fn flipped(self) -> Self {
        match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        }
    }
}

/// 並べる間隔を短い順に返す｡
///
/// `min_fetch_interval_seconds` を下回る間隔は `config` が起動時に拒否するのと
/// 同じ値なので出さない｡今の間隔が [`CHOICES`] に無い値 (`config.toml` に手で
/// 書いた 45 分など) なら加える — チェックの付いた行が必ず 1 つあるように｡
fn choices(min_fetch_interval_seconds: u32, current: u32) -> Vec<u32> {
    let mut choices: Vec<u32> = CHOICES
        .into_iter()
        .filter(|seconds| *seconds >= min_fetch_interval_seconds)
        .chain([current])
        .collect();
    choices.sort_unstable();
    choices.dedup();
    choices
}

/// 覚えた間隔を今の設定に合わせて使う｡覚えていなければ設定のまま｡
///
/// 覚えた後に `min_fetch_interval_seconds` が上げられていることがあるので､
/// その下限までは引き上げる｡
pub(super) fn effective_interval(remembered: Option<u32>, configured: u32, floor: u32) -> u32 {
    remembered.map_or(configured, |seconds| seconds.max(floor))
}

/// この間隔が 1 時間に課金しうる post の最大数｡どのポーリングも source ごとに
/// `max_results` 件を新着で返した場合の数で､実際は同日 dedup で下回る｡
fn posts_per_hour(interval_seconds: u32, max_results: u32, sources: usize) -> u64 {
    let per_poll =
        u64::from(max_results).saturating_mul(u64::try_from(sources).unwrap_or(u64::MAX));
    per_poll
        .saturating_mul(3_600)
        .checked_div(u64::from(interval_seconds))
        .unwrap_or(u64::MAX)
}

/// 間隔の書き方: "3 minutes"､"1 hour"｡端数があれば "1h 30m" の形へ落ちる｡
fn interval_label(seconds: u32) -> String {
    let plural = |count: u32, unit: &str| {
        let suffix = if count == 1 { "" } else { "s" };
        format!("{count} {unit}{suffix}")
    };
    if seconds >= 3_600 && seconds.is_multiple_of(3_600) {
        plural(seconds.div_euclid(3_600), "hour")
    } else if (60..3_600).contains(&seconds) && seconds.is_multiple_of(60) {
        plural(seconds.div_euclid(60), "minute")
    } else {
        countdown::countdown(i64::from(seconds))
    }
}

impl TimelineView {
    /// footer のカウントダウンを押したとき｡開閉するだけで何も費やさない｡
    pub(super) fn toggle_interval_picker(&mut self, cx: &mut Context<'_, Self>) {
        self.interval_picker = self.interval_picker.flipped();
        cx.notify();
    }

    /// 選んだ間隔を効かせ､覚える｡
    ///
    /// 走っているループは古い間隔を捕獲しているので始め直す｡次のポーリングは
    /// 今から丸ごと 1 間隔後になる (`poll_due_at` が `started_at` を下回らない)
    /// ので､選んだこと自体がポーリングを買うことは無い｡
    fn choose_interval(&mut self, seconds: u32, cx: &mut Context<'_, Self>) {
        self.interval_picker = IntervalPicker::Closed;
        self.config.auto_refresh_interval_seconds = seconds;
        self.window_state.auto_refresh_interval_seconds = Some(seconds);
        self.persist_window_state(cx);
        if let Some(situation) = self.refresh_situation.as_mut() {
            situation.interval_seconds = seconds;
            situation.started_at = oauth::unix_now();
        }
        if self.auto_refresh.is_some() {
            self.start_auto_refresh(cx);
        }
        self.reload_notice = Some(ReloadNotice::Outcome(
            format!("Auto-refresh every {}.", interval_label(seconds)).into(),
        ));
        cx.notify();
    }

    /// footer のカウントダウン｡プルダウンの入口を兼ねるので記号を添える｡
    pub(super) fn interval_trigger(&self, label: String, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = self.theme;
        div()
            .addressable("auto-refresh-countdown")
            .flex()
            .items_center()
            // 記号の svg 自体に余白があるので字との間は狭くてよい｡ここが
            // 広がると既定の幅で隣の sync の期限が "…" で切れる｡
            .gap_0p5()
            // #156: HIG の "Keep actions with text labels separate" — 右の
            // padding が reload の記号との間隔を帯の `gap_3` より広げる｡
            .px_1()
            .rounded(theme::RADIUS_CONTROL)
            .text_size(theme::TEXT_META)
            .text_color(rgb(theme.text_tertiary))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme.control_hover_overlay)))
            .active(|style| style.bg(rgba(theme.control_pressed_overlay)))
            .child(label)
            .child(
                svg()
                    .path(assets::PULLDOWN_ICON)
                    .size(CHEVRON_SIZE)
                    .text_color(rgb(theme.text_tertiary)),
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_interval_picker(cx);
            }))
            .into_any_element()
    }

    /// メニューの 1 行: チェック､間隔､右端に 1 時間あたりの最大額｡
    fn interval_item(&self, seconds: u32, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = self.theme;
        let posts = posts_per_hour(seconds, self.config.max_results, self.sources.len());
        let cost = usage::estimated_amount(posts, self.config.post_resource_price);
        let selected = seconds == self.config.auto_refresh_interval_seconds;
        div()
            .addressable(format!("interval-{seconds}"))
            .flex()
            .items_center()
            .px_2()
            .py_1()
            .rounded(theme::RADIUS_CONTROL)
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme.control_hover_overlay)))
            .active(|style| style.bg(rgba(theme.control_pressed_overlay)))
            .child(
                div()
                    .w(CHECK_WIDTH)
                    .flex_none()
                    .text_color(rgb(theme.accent))
                    .when(selected, |check| check.child("✓")),
            )
            .child(interval_label(seconds))
            .child(
                div()
                    .ml_auto()
                    .text_size(theme::TEXT_META)
                    .text_color(rgb(theme.text_muted))
                    .child(format!("up to ${cost:.2}/h")),
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.choose_interval(seconds, cx);
            }))
            .into_any_element()
    }

    /// 間隔のメニュー｡閉じているか､数えるループが無ければ `None`｡
    ///
    /// ウィンドウ全体を覆う透明な層の上に置く｡外側のクリックはこの層が
    /// 受けて閉じるだけで､背後の post には届かない (`sync_dialog` と同じ形)｡
    pub(super) fn interval_menu(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if self.interval_picker == IntervalPicker::Closed || self.refresh_situation.is_none() {
            return None;
        }
        let theme = self.theme;
        let items: Vec<AnyElement> = choices(
            self.config.min_fetch_interval_seconds,
            self.config.auto_refresh_interval_seconds,
        )
        .into_iter()
        .map(|seconds| self.interval_item(seconds, cx))
        .collect();
        let menu = div()
            .addressable("interval-menu")
            // 見出しや余白のクリックを外側のクリックとして扱わせない｡
            .occlude()
            .absolute()
            .bottom(theme::STATUS_BAR_HEIGHT)
            .right(theme::ROW_PAD_X)
            .mb_1()
            .w(MENU_WIDTH)
            .p_1()
            .flex()
            .flex_col()
            .bg(rgb(theme.bg_header))
            .border_1()
            .border_color(rgb(theme.border))
            .rounded(theme::RADIUS_CONTROL)
            .shadow_md()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(theme::TEXT_META)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text_muted))
                    .child("Refresh every"),
            )
            .children(items);
        Some(
            div()
                .addressable("interval-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.interval_picker = IntervalPicker::Closed;
                    cx.notify();
                }))
                .child(menu)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_below_the_fetch_floor_are_not_offered() {
        assert_eq!(choices(60, 3_600), CHOICES);
        assert_eq!(choices(900, 3_600), vec![1_800, 3_600, 10_800]);
    }

    #[test]
    fn a_hand_written_interval_joins_the_choices_in_order() {
        assert_eq!(
            choices(60, 2_700),
            vec![180, 600, 1_800, 2_700, 3_600, 10_800]
        );
    }

    #[test]
    fn a_remembered_interval_wins_but_never_dips_under_the_floor() {
        assert_eq!(effective_interval(None, 3_600, 60), 3_600);
        assert_eq!(effective_interval(Some(600), 3_600, 60), 600);
        assert_eq!(effective_interval(Some(180), 3_600, 300), 300);
    }

    #[test]
    fn the_hourly_ceiling_counts_every_source() {
        assert_eq!(posts_per_hour(180, 20, 1), 400);
        assert_eq!(posts_per_hour(3_600, 20, 1), 20);
        assert_eq!(posts_per_hour(3_600, 20, 2), 40);
    }

    #[test]
    fn labels_spell_out_the_unit() {
        assert_eq!(interval_label(60), "1 minute");
        assert_eq!(interval_label(180), "3 minutes");
        assert_eq!(interval_label(3_600), "1 hour");
        assert_eq!(interval_label(10_800), "3 hours");
        assert_eq!(interval_label(5_400), "1h 30m");
        assert_eq!(interval_label(90), "1m");
    }
}
