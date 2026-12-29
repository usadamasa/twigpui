//! 自動更新の間隔をウィンドウから選ぶ行｡
//!
//! footer のカウントダウン ("Auto-refresh in 42m") を押すと､footer の 1 段上に
//! 選べる間隔が並ぶ｡選ぶとその場で効き､次の起動でも残る
//! ([`crate::window_state::WindowState::auto_refresh_interval_seconds`])｡
//!
//! 間隔は支出のつまみなので ([`super::auto_refresh`] のモジュール doc)､
//! どの選択肢も 1 時間あたりの最大額を並べて出す｡1 日の上限
//! (`daily_post_budget`) は間隔を変えても動かない｡

use gpui::{AnyElement, Context, div, prelude::*, rgb, rgba};
use serde::{Deserialize, Serialize};

use super::render::Addressable;
use super::{ReloadNotice, TimelineView, countdown, oauth};
use crate::{theme, usage};

/// 並べる間隔 (秒)｡
const CHOICES: [u32; 5] = [180, 600, 1_800, 3_600, 10_800];

/// 間隔の行が開いているか｡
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

/// `min_fetch_interval_seconds` を下回らない選択肢だけを返す｡下回る間隔は
/// `config` が起動時に拒否するのと同じ値で､ここから選べてはならない｡
fn choices(min_fetch_interval_seconds: u32) -> impl Iterator<Item = u32> {
    CHOICES
        .into_iter()
        .filter(move |seconds| *seconds >= min_fetch_interval_seconds)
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

/// 間隔の短い書き方: "3m"､"1h"｡
fn interval_label(seconds: u32) -> String {
    if seconds >= 3_600 && seconds.is_multiple_of(3_600) {
        format!("{}h", seconds.div_euclid(3_600))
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

    /// footer の 1 段上に並ぶ選択肢｡閉じているか､数えるループが無ければ `None`｡
    pub(super) fn interval_row(
        &self,
        bg_alpha: u8,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if self.interval_picker == IntervalPicker::Closed || self.refresh_situation.is_none() {
            return None;
        }
        let theme = self.theme;
        let current = self.config.auto_refresh_interval_seconds;
        let choices = choices(self.config.min_fetch_interval_seconds).map(|seconds| {
            let posts = posts_per_hour(seconds, self.config.max_results, self.sources.len());
            let cost = usage::estimated_amount(posts, self.config.post_resource_price);
            let color = if seconds == current {
                theme.text
            } else {
                theme.accent
            };
            div()
                .addressable(format!("interval-{seconds}"))
                .text_color(rgb(color))
                .cursor_pointer()
                .child(format!("{} (${cost:.2}/h)", interval_label(seconds)))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.choose_interval(seconds, cx);
                }))
        });
        Some(
            div()
                .addressable("interval-row")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .px(theme::ROW_PAD_X)
                .py_1()
                .bg(rgba(theme::with_alpha(theme.bg_header, bg_alpha)))
                .border_t_1()
                .border_color(rgb(theme.border))
                .text_size(theme::TEXT_META)
                .child(
                    div()
                        .text_color(rgb(theme.text_muted))
                        .child("Refresh every (max cost)"),
                )
                .children(choices)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_below_the_fetch_floor_are_not_offered() {
        assert_eq!(choices(60).collect::<Vec<_>>(), CHOICES);
        assert_eq!(choices(900).collect::<Vec<_>>(), vec![1_800, 3_600, 10_800]);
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
    fn labels_are_short() {
        assert_eq!(interval_label(180), "3m");
        assert_eq!(interval_label(3_600), "1h");
        assert_eq!(interval_label(10_800), "3h");
    }
}
