//! 消息只在顶栏内呈现。此处只缓存来源标识和图标，不保留可在撤权后泄露的历史正文。
mod paint;
#[cfg(test)]
mod tests;

use super::{
    api::{Activity, Banner, BannerAction, BannerKind, Page},
    notifications::UnreadSummary,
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
    Overview,
    Unread(u64),
    Status(Page),
    Tools,
    Activity(Page),
    Playback(u64),
    Message(Key, BannerAction),
}

impl Hit {
    pub(crate) fn of(data: &Summary, part: Part) -> Option<Self> {
        if let Some(preview) = &data.compact.preview {
            let key = (data.primary.as_ref()?.page, preview.id);
            // 顶栏只进入未读列表。保留来源标识用于校验按下和松开，不在此处处理单条通知。
            if key.0 == Page::Notifications {
                return match part {
                    Part::Body => Some(Self::Unread(preview.id)),
                    Part::Status => data.compact.status.as_ref().map(|activity| Self::Status(activity.page)),
                    Part::Tools => Some(Self::Tools),
                    _ => None,
                };
            }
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
                    .map_or(Self::Overview, |a| Self::Activity(a.page)),
            ),
            Part::Tools => Some(Self::Tools),
            Part::Playback if data.primary.as_ref()?.page == Page::Music => {
                Some(Self::Playback(data.track_key))
            }
            _ => None,
        }
    }

    pub(crate) fn preview_key(self) -> Option<Key> {
        match self {
            Self::Unread(id) => Some((Page::Notifications, id)),
            Self::Message(key, _) => Some(key),
            _ => None,
        }
    }

    pub(crate) fn part(self) -> Part {
        match self {
            Self::Message(_, BannerAction::Dismiss) => Part::Dismiss,
            Self::Status(_) => Part::Status,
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

    /// 只按来源和通知身份复用图标。新消息不会继承旧消息的悬停权限。
    fn bind(
        &mut self,
        key: Key,
        kind: BannerKind,
        resolved: Option<&Arc<Pixmap>>,
        icon: impl FnOnce() -> Option<Pixmap>,
    ) {
        if self.key != Some(key) {
            self.clear();
            self.key = Some(key);
        }
        // 独立模式下没有程序坞图标列表。后台返回真实图标后可原位替换备用图标。
        if let Some(image) = resolved {
            self.icon = Some(image.clone());
        } else if self.icon.is_none() {
            let image = icon()
                .filter(|image| image.pixels().iter().any(|pixel| pixel.alpha() != 0))
                .unwrap_or_else(|| paint::fallback(kind));
            self.icon = Some(Arc::new(image));
        }
    }

    /// 提醒到期只收回正文。来源、确切条数和未知标记始终来自当前可见的未读记录。
    pub(super) fn present_unread(
        &mut self,
        summary: &mut Summary,
        unread: &UnreadSummary,
        preview: Option<&Banner>,
        mode: PreviewMode,
        icon: impl FnOnce() -> Option<Pixmap>,
    ) {
        self.bind((Page::Notifications, unread.id), unread.kind, unread.icon.as_ref(), icon);
        // 审批、录屏等重要状态与常驻提醒并排显示。此时正文不占用状态操作区。
        summary.compact.status = summary.primary.take().filter(|activity| activity.priority >= 80);
        let revealed = preview.filter(|b| {
            summary.compact.status.is_none() && b.page == Page::Notifications && b.id == unread.id
                && (mode == PreviewMode::Direct || mode == PreviewMode::Hover && self.pinned().is_some())
        });
        let title = match revealed {
            Some(banner) => caption(banner, true),
            None if unread.count > 0 => format!("{} · {}", unread.app, t("Total unread")),
            None => unread.app.clone(),
        };
        summary.unread = unread.count;
        summary.attention = unread.unknown;
        Self::show(summary, Page::Notifications, title, Preview {
            id: unread.id,
            icon: self.icon.clone(),
            count: unread.count,
            unknown: unread.unknown,
            icon_only: revealed.is_none(),
        });
    }

    /// 短时预览只使用来源模块授权的标题和正文。
    pub(super) fn present(
        &mut self,
        summary: &mut Summary,
        banner: &Banner,
        mode: PreviewMode,
        icon: impl FnOnce() -> Option<Pixmap>,
    ) {
        self.bind((banner.page, banner.id), banner.kind, None, icon);
        summary.compact.status = None;
        let reveal =
            mode == PreviewMode::Direct || mode == PreviewMode::Hover && self.pinned().is_some();
        Self::show(summary, banner.page, caption(banner, reveal), Preview {
            id: banner.id,
            icon: self.icon.clone(),
            count: banner.count.min(u32::MAX as usize) as u32,
            unknown: false,
            icon_only: mode == PreviewMode::Icon,
        });
    }

    fn show(summary: &mut Summary, page: Page, title: String, preview: Preview) {
        summary.primary = Some(Activity::new(page, 60, title, preview.count));
        summary.compact.preview = Some(preview);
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
