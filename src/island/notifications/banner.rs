//! 胶囊与列表共享同一条通知。权限变更后重新取值，不能沿用前一帧的正文。
use super::{Client, Context, Effect, Notifications, Page};
use crate::i18n::t;
use crate::island::api::{Banner, BannerAction, BannerKind};
use std::time::Instant;

impl Notifications {
    pub(super) fn notification_banner(&self, ctx: &Context<'_>) -> Option<Banner> {
        if !ctx.enabled
            || !ctx.visible
            || ctx.quiet
            || ctx.typing
            || ctx.page.is_some()
            || self.opening.is_some()
        {
            return None;
        }
        let entry = self.inbox.preview()?;
        let client = entry.app.client;
        if entry.stamp.is_some() {
            if !self.permitted(ctx) || !self.policy.accepts(&entry.app) {
                return None;
            }
        } else if !client.enabled(ctx) {
            return None;
        }
        let kind = match client {
            Client::WeChat => BannerKind::WeChat,
            Client::QQ => BannerKind::QQ,
            Client::Telegram => BannerKind::Telegram,
            Client::WeCom => BannerKind::WeCom,
            Client::DingTalk => BannerKind::DingTalk,
            Client::Feishu => BannerKind::Feishu,
            Client::Other => BannerKind::Other,
        };
        let details = entry.stamp.is_some() && ctx.on("messages") && self.policy.messages;
        Some(Banner {
            arrived: self.inbox.preview_at()?,
            page: Page::Notifications,
            id: entry.id.into(),
            kind,
            app_id: entry.app.id.clone(),
            window: entry.window,
            app: entry.app.name.clone(),
            title: if details && !entry.title.is_empty() {
                entry.title.clone()
            } else {
                t("New notification").into()
            },
            body: if details {
                entry.body.chars().take(160).collect()
            } else {
                String::new()
            },
            // 仅有闪烁信号时不显示数量，即使同一批次中还有其他应用的真实消息。
            count: if entry.stamp.is_some() { self.inbox.burst_count() } else { 0 },
        })
    }

    pub(super) fn handle_banner(
        &mut self,
        ctx: &Context<'_>,
        id: u64,
        action: BannerAction,
    ) -> Vec<Effect> {
        let Ok(id) = u32::try_from(id) else {
            return vec![];
        };
        if action == BannerAction::Retire {
            self.inbox.retire_preview(id);
            return vec![];
        }
        if action == BannerAction::Hover(false) {
            if self.inbox.preview().is_some_and(|n| n.id == id) {
                self.inbox.hover(false, Instant::now());
            }
            return vec![];
        }
        if self
            .notification_banner(ctx)
            .is_none_or(|b| b.id != u64::from(id))
        {
            return vec![];
        }
        match action {
            BannerAction::Hover(value) => self.inbox.hover(value, Instant::now()),
            BannerAction::Open => {
                let effects = self.open_banner(ctx, id);
                if self.opening == Some(id) {
                    self.inbox.retire_preview(id);
                }
                return effects;
            }
            BannerAction::Dismiss => self.dismiss_banner(id),
            BannerAction::Retire => {}
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::notifications::{inbox::Stamp, Access, App, Notice, Policy};
    use serde_json::json;

    #[test]
    fn capsule_flash_never_inherits_message_counts_or_text_from_another_app() {
        let settings = json!({"wechat":true, "messages":true, "notifications":true, "notice_other":true});
        let ctx = Context {
            host: 0, window: 0, page: None, settings: &settings, enabled: true,
            quiet: false, typing: false, visible: true, foreground: 0,
        };
        let mut notices = Notifications::default();
        notices.policy = Policy::read(&ctx);
        let message = Notice::from_toast(
            App::from_id("sample.app", "Demo").unwrap(),
            Stamp { id: 1, created: 133_000_000_000_000_000 },
            &["Private".into(), "Sample".into()],
        );
        let flash = Notice::from_flash(Client::WeChat, 3, 6, message.at);
        let now = Instant::now();
        notices.inbox.push(message, &notices.policy, now, false);
        notices.inbox.push(flash, &notices.policy, now, false);
        let banner = notices.notification_banner(&ctx).unwrap();
        assert_eq!(banner.kind, BannerKind::WeChat);
        assert_eq!(banner.count, 0);
        assert_eq!(banner.title, t("New notification"));
        assert!(banner.body.is_empty());
    }

    #[test]
    fn banner_rechecks_content_permission_and_rejects_stale_dismissal() {
        let settings = json!({"messages":true,"notifications":true,"notice_connected":true,"notice_other":true});
        let mut ctx = Context {
            host: 0,
            window: 0,
            page: None,
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        let mut policy = Policy::default();
        policy.other = true;
        policy.messages = true;
        notices.policy = policy;
        let entry = Notice::from_toast(
            App::from_id("sample.app", "Demo").unwrap(),
            Stamp {
                id: 1,
                created: 133_000_000_000_000_000,
            },
            &["Lin".into(), "Sample".into()],
        );
        let id = u64::from(entry.id);
        notices.receive(&ctx, Instant::now(), entry);
        let banner = notices.notification_banner(&ctx).unwrap();
        assert_eq!((&*banner.title, &*banner.body), ("Lin", "Sample"));
        let mut hidden = settings.clone();
        hidden["messages"] = false.into();
        ctx.settings = &hidden;
        notices.handle_banner(&ctx, id + 1, BannerAction::Dismiss);
        let redacted = notices.notification_banner(&ctx).unwrap();
        assert!(redacted.body.is_empty() && redacted.title != "Lin");
        ctx.typing = true;
        assert!(notices.notification_banner(&ctx).is_none());
        ctx.typing = false;
        notices.handle_banner(&ctx, id, BannerAction::Dismiss);
        assert!(notices.notification_banner(&ctx).is_none());
    }
}
