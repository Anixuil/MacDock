//! 消息只在顶栏内呈现。此处只缓存来源标识和图标，不保留可在撤权后泄露的历史正文。
mod paint;
#[cfg(test)]
mod tests;

use super::{
    api::{Activity, Banner, BannerAction, Page},
    settings::PreviewMode,
    strip::{Part, Preview, Summary},
};
use crate::i18n::t;
use std::sync::Arc;
use tiny_skia::Pixmap;

pub(crate) type Key = (Page, u64);

/// 指针按下、松开和主循环分发都校验同一个目标，避免切歌或连发通知导致误操作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    Clock,
    Tools,
    Activity(Page),
    Playback(u64),
    Message(Key, BannerAction),
}

impl Hit {
    pub(crate) fn of(data: &Summary, part: Part) -> Option<Self> {
        if let Some(preview) = &data.compact.preview {
            let key = (data.primary.as_ref()?.page, preview.id);
            return match part {
                Part::Body => Some(Self::Message(key, BannerAction::Open)),
                Part::Dismiss => Some(Self::Message(key, BannerAction::Dismiss)),
                _ => None,
            };
        }
        match part {
            Part::Body => Some(
                data.primary
                    .as_ref()
                    .map_or(Self::Clock, |a| Self::Activity(a.page)),
            ),
            Part::Tools => Some(Self::Tools),
            Part::Playback if data.primary.as_ref()?.page == Page::Music => {
                Some(Self::Playback(data.track_key))
            }
            _ => None,
        }
    }

    pub(crate) fn part(self) -> Part {
        match self {
            Self::Message(_, BannerAction::Dismiss) => Part::Dismiss,
            Self::Tools => Part::Tools,
            Self::Playback(_) => Part::Playback,
            _ => Part::Body,
        }
    }
}

/// 鼠标悬停和键盘焦点分别占用计时器。只有最后一个离开后才允许切换到待显示的下一条。
#[derive(Default)]
pub(crate) struct Inline {
    key: Option<Key>,
    icon: Option<Arc<Pixmap>>,
    pointer: bool,
    focused: bool,
}

impl Inline {
    pub(super) fn pinned(&self) -> Option<Key> {
        self.key.filter(|_| self.pointer || self.focused)
    }

    pub(super) fn hold(&mut self, key: Key, focus: bool, active: bool) -> Option<BannerAction> {
        if self.key != Some(key) {
            return None;
        }
        let before = self.pinned().is_some();
        if focus {
            self.focused = active;
        } else {
            self.pointer = active;
        }
        let after = self.pinned().is_some();
        (before != after).then_some(BannerAction::Hover(after))
    }

    pub(super) fn clear(&mut self) -> Option<Key> {
        let old = self.pinned();
        *self = Self::default();
        old
    }

    /// 展示快照来自已执行权限检查的模块。源变化时旧标题、悬停和图标都不能跨到新消息。
    pub(super) fn present(
        &mut self,
        summary: &mut Summary,
        banner: &Banner,
        mode: PreviewMode,
        icon: impl FnOnce() -> Option<Pixmap>,
    ) {
        let key = (banner.page, banner.id);
        if self.key != Some(key) {
            self.clear();
            self.key = Some(key);
            let image = icon()
                .filter(|image| image.pixels().iter().any(|pixel| pixel.alpha() != 0))
                .unwrap_or_else(|| paint::fallback(banner.kind));
            self.icon = Some(Arc::new(image));
        }
        let reveal =
            mode == PreviewMode::Direct || mode == PreviewMode::Hover && self.pinned().is_some();
        let title = caption(banner, reveal);
        let count = banner.count.min(u32::MAX as usize) as u32;
        summary.primary = Some(Activity::new(banner.page, 60, title, count));
        summary.compact.preview = Some(Preview {
            id: banner.id,
            icon: self.icon.clone(),
            count,
            icon_only: mode == PreviewMode::Icon,
        });
        // 正在后台播放的曲目不能把波形或跨窗口封面带到消息上。
        summary.playing = false;
        summary.music_open = false;
        summary.track_key = 0;
        summary.track_title = None;
        summary.cover = None;
    }
}

/// 未授权时来源只提供通用标题。短通知允许只带标题，不能据正文是否为空放宽展示。
fn caption(banner: &Banner, reveal: bool) -> String {
    let hidden = if banner.page == Page::Mail {
        t("New email")
    } else {
        t("New notification")
    };
    if !reveal || (banner.title == hidden && banner.body.is_empty()) {
        return banner.app.clone();
    }
    let mut parts = [banner.title.trim(), banner.body.trim()]
        .into_iter()
        .filter(|s| !s.is_empty() && *s != hidden);
    let Some(first) = parts.next() else {
        return banner.app.clone();
    };
    let text = match parts.next() {
        Some(body) if first != body => format!("{first} · {body}"),
        _ => first.to_owned(),
    };
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}
