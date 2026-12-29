//! Public usernames only. Telegram's resolve link accepts optional actions,
//! but this module generates only the domain parameter from a validated name.
//! https://core.telegram.org/api/links#public-username-links
use super::super::api::{Context, Effect, Page};
use super::inbox::{token, App, Client, Notice, Policy, Stamp};
use super::{windows_feed, Notifications, Screen};
use crate::i18n::t;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub(super) const OPEN: u32 = 0x0c00_0000;
pub(super) const CONFIRM: u32 = 0x0d00_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Username(String);

impl Username {
    pub(super) fn parse(title: &str) -> Option<Self> {
        // Only ordinary usernames. No trimming, decoding, link parsing,
        // embedded mentions or guessing from a display name.
        let name = title.strip_prefix('@')?;
        let bytes = name.as_bytes();
        if !(5..=32).contains(&bytes.len())
            || !bytes[0].is_ascii_alphabetic()
            || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
            || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return None;
        }
        Some(Self(name.to_owned()))
    }

    fn link(&self) -> String {
        format!("tg://resolve?domain={}", self.0)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    id: u32,
    pub stamp: Stamp,
    app: String,
    username: Username,
}

impl Target {
    fn from_notice(item: &Notice) -> Option<Self> {
        let target = Self {
            id: item.id,
            stamp: item.stamp?,
            app: item.app.id.clone(),
            username: item.public_chat.clone()?,
        };
        (target.stamp.created > 0
            && target.matches(&item.app, target.stamp)
            && target.matches_title(&item.title))
        .then_some(target)
    }

    pub(super) fn matches(&self, app: &App, stamp: Stamp) -> bool {
        app.client == Client::Telegram
            && Client::app_id(&app.id) == Client::Telegram
            && app.id == self.app
            && stamp == self.stamp
    }

    pub(super) fn matches_title(&self, title: &str) -> bool {
        title.strip_prefix('@') == Some(self.username.0.as_str())
    }
}

pub(super) struct Intent {
    owner: isize,
    token: u32,
    target: Target,
    submitted: bool,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Intent {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Launch {
    pub token: u32,
    target: Target,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Opened,
    Failed,
    Stale,
    Cancelled,
}

impl Launch {
    fn attempt(&self, current: impl FnOnce(&Target) -> bool, open: impl FnOnce(&str) -> bool) -> Outcome {
        if self.cancelled.load(Ordering::Acquire) {
            return Outcome::Cancelled;
        }
        if !current(&self.target) {
            return Outcome::Stale;
        }
        let link = self.target.username.link();
        if self.cancelled.load(Ordering::Acquire) {
            return Outcome::Cancelled;
        }
        if open(&link) {
            Outcome::Opened
        } else {
            Outcome::Failed
        }
    }

    pub(super) fn open(&self, initialized: bool) -> Outcome {
        if !initialized {
            return Outcome::Failed;
        }
        self.attempt(windows_feed::current_telegram, |link| {
            // SAFETY: the URI contains only the fixed scheme, action and
            // validated ASCII username. No shell arguments or body text.
            unsafe {
                ShellExecuteW(
                    HWND::default(),
                    w!("open"),
                    &HSTRING::from(link),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
                .0 as isize
                    > 32
            }
        })
    }
}

impl Notifications {
    pub(super) fn chat_target(&self, ctx: &Context<'_>, id: u32) -> Option<Target> {
        if !ctx.enabled
            || !self.permitted(ctx)
            || self.refused
            || !ctx.on("messages")
            || !self.policy.messages
            || !Client::Telegram.enabled(ctx)
        {
            return None;
        }
        let item = self.inbox.by_id(id)?;
        if item.app.client != Client::Telegram
            || !self.policy.accepts(&item.app)
            || !Policy::read(ctx).accepts(&item.app)
        {
            return None;
        }
        Target::from_notice(item)
    }

    pub(super) fn chat_pending(&self, id: u32) -> bool {
        self.telegram
            .as_ref()
            .is_some_and(|intent| intent.submitted && intent.target.id == id)
    }

    pub(super) fn leave_chat(&mut self) {
        if let Some(intent) = self.telegram.as_ref().filter(|p| p.submitted) {
            // Shell activation can close the reader before its success event
            // arrives. Keep the receipt but cancel work still in the queue.
            intent.cancelled.store(true, Ordering::Release);
        } else {
            self.telegram = None;
        }
    }

    pub(super) fn invalidate_stale_chat(&mut self, ctx: &Context<'_>) {
        if self
            .telegram
            .as_ref()
            .is_some_and(|intent| self.chat_target(ctx, intent.target.id).as_ref() != Some(&intent.target))
        {
            self.telegram = None;
        }
    }

    pub(super) fn ask_chat(&mut self, ctx: &Context<'_>, id: u32) -> Vec<Effect> {
        if self.screen != Screen::Reader(id)
            || ctx.page != Some(Page::Notifications)
            || ctx.window == 0
            || ctx.typing
            || self.opening.is_some()
            || self.chat_pending(id)
        {
            return vec![];
        }
        let Some(target) = self.chat_target(ctx, id) else {
            return vec![];
        };
        let token = CONFIRM | token();
        let message = format!("{}\n\n@{}\n\n{}", t("Open this public chat in Telegram?"),
            target.username.0, t("Check the username from the notification title. The sender is unverified. No message will be sent."));
        self.telegram = Some(Intent {
            owner: ctx.window,
            token,
            target,
            submitted: false,
            cancelled: Arc::default(),
        });
        vec![Effect::Confirm(token, message)]
    }

    fn authorize_chat(&mut self, ctx: &Context<'_>, token: u32) -> Option<Launch> {
        if self.telegram.as_ref()?.submitted {
            return None;
        }
        let mut intent = self.telegram.take()?;
        let id = intent.target.id;
        if intent.token != token
            || intent.owner != ctx.window
            || ctx.page != Some(Page::Notifications)
            || self.screen != Screen::Reader(id)
            || ctx.typing
            || self.opening.is_some()
            || self.chat_target(ctx, id).as_ref() != Some(&intent.target)
        {
            return None;
        }
        intent.submitted = true;
        let launch = Launch {
            token,
            target: intent.target.clone(),
            cancelled: intent.cancelled.clone(),
        };
        self.telegram = Some(intent);
        Some(launch)
    }

    pub(super) fn confirm_chat(&mut self, ctx: &Context<'_>, token: u32) -> Vec<Effect> {
        let Some(launch) = self.authorize_chat(ctx, token) else {
            return vec![];
        };
        let id = launch.target.id;
        if self.client(ctx).is_some_and(|worker| worker.open_chat(launch)) {
            if let Some(notice) = self.inbox.by_id(id) {
                self.focus.begin(notice, std::time::Instant::now());
            }
            vec![Effect::Refresh]
        } else {
            self.finish_chat(ctx, token, Outcome::Failed)
        }
    }

    pub(super) fn finish_chat(&mut self, ctx: &Context<'_>, token: u32, result: Outcome) -> Vec<Effect> {
        if !self
            .telegram
            .as_ref()
            .is_some_and(|p| p.token == token && p.submitted)
        {
            return vec![];
        }
        let Some(intent) = self.telegram.take() else {
            return vec![];
        };
        let id = intent.target.id;
        if result != Outcome::Opened {
            self.focus.cancel(id);
        }
        if self.chat_target(ctx, id).as_ref() != Some(&intent.target) {
            return vec![Effect::Refresh];
        }
        let same_reader = ctx.page == Some(Page::Notifications)
            && ctx.window == intent.owner
            && self.screen == Screen::Reader(id)
            && !intent.cancelled.load(Ordering::Acquire);
        let mut effects = vec![Effect::Refresh];
        match result {
            Outcome::Opened => {
                self.inbox.mark(id);
                if same_reader {
                    effects.push(Effect::Close);
                }
            }
            Outcome::Stale => {
                if let Some(item) = self.inbox.items.iter_mut().find(|n| n.id == id) {
                    item.public_chat = None;
                }
                if same_reader {
                    effects.push(Effect::Toast(t("Notification no longer available").into()));
                }
            }
            Outcome::Failed if same_reader => {
                effects.push(Effect::Toast(
                    t("Could not open the public chat. Open Telegram instead.").into(),
                ));
            }
            _ => {}
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::api::{Action, Module, Row};
    use serde_json::{json, Value};
    use std::time::Instant;

    fn approved() -> Value {
        json!({"notifications":true, "notice_connected":true, "notice_telegram":true, "messages":true})
    }

    fn context(settings: &Value) -> Context<'_> {
        Context {
            settings,
            enabled: true,
            host: 0,
            window: 42,
            page: Some(Page::Notifications),
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    fn item(id: u32, title: &str) -> Notice {
        Notice::from_toast(
            App::from_id("Telegram.Desktop", "Telegram").unwrap(),
            Stamp {
                id,
                created: 133_000_000_000_000_000 + i64::from(id),
            },
            &[title.to_owned(), "@BodyOnly".to_owned()],
        )
    }

    fn reader(ctx: &Context<'_>, title: &str) -> (Notifications, u32) {
        let mut notices = Notifications::default();
        notices.access = windows_feed::Access::Allowed;
        notices.policy = Policy::read(ctx);
        let first = item(1, title);
        let id = first.id;
        notices.inbox.push(first, &notices.policy, Instant::now(), true);
        let open = notices
            .render(ctx)
            .into_iter()
            .find_map(|row| match row {
                Row::Item { id, .. } if id > 100 => Some(id),
                _ => None,
            })
            .unwrap();
        notices.handle(ctx, Action::Click(open));
        assert_eq!(notices.screen, Screen::Reader(id));
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        assert!(notices.telegram.is_none() && notices.clients.is_none());
        (notices, id)
    }

    fn propose(notices: &mut Notifications, ctx: &Context<'_>, id: u32) -> u32 {
        let effects = notices.handle(ctx, Action::Click(OPEN | id));
        let [Effect::Confirm(token, message)] = effects.as_slice() else {
            panic!()
        };
        assert!(message.contains("@Test_42") && !message.contains("@BodyOnly"));
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        assert!(notices.clients.is_none());
        *token
    }

    #[test]
    fn public_links_use_only_the_complete_raw_first_node_and_a_fixed_scheme() {
        let value = Username::parse("@Test_42").unwrap();
        assert_eq!(value.link(), "tg://resolve?domain=Test_42");
        assert!(Username::parse("@abcde").is_some());
        assert!(Username::parse(&format!("@{}", "a".repeat(32))).is_some());
        assert!(Username::parse(&format!("@{}", "a".repeat(33))).is_none());
        for title in [
            "",
            "@abcd",
            "@12345",
            "Test_42",
            "@_user1",
            "@user_",
            "@Test_42 ",
            " @Test_42",
            "@Test_42\n",
            "@Test_42\u{202e}",
            "Alice (@Test_42)",
            "＠Test_42",
            "@Ｔest_42",
            "@Test_42&text=hello",
            "@Test_42?start=1",
            "@Test%42",
            "@Test_42/1",
            "@Test_42#data",
            "https://t.me/Test_42",
            "tg://resolve?domain=Test_42",
        ] {
            assert!(item(1, title).public_chat.is_none(), "{title:?}");
        }
        let fake = Notice::from_toast(
            App::from_id("not.an.im", "Telegram").unwrap(),
            Stamp { id: 1, created: 2 },
            &["@Test_42".into()],
        );
        assert!(Target::from_notice(&fake).is_none());
    }

    #[test]
    fn missing_title_and_redacted_previews_never_offer_a_public_chat() {
        let settings = approved();
        let ctx = context(&settings);
        for title in ["", "A display name", " @Test_42", "@Test_42\n"] {
            let (mut notices, id) = reader(&ctx, title);
            assert!(notices.handle(&ctx, Action::Click(OPEN | id)).is_empty());
            assert!(!notices.render(&ctx).iter().any(|row| {
                matches!(row, Row::Buttons(buttons) if buttons.iter().any(|(key, _)| *key == (OPEN | id)))
            }));
        }
        let (mut notices, id) = reader(&ctx, "@Test_42");
        notices.policy.messages = false;
        notices.inbox.apply(&notices.policy, true, &ctx);
        let redacted = notices.inbox.by_id(id).unwrap();
        assert!(redacted.title.is_empty() && redacted.public_chat.is_none());
    }

    #[test]
    fn revoked_permissions_replaced_toasts_and_old_confirmations_are_inert() {
        let settings = approved();
        let ctx = context(&settings);
        for flag in [
            "notice_connected",
            "notifications",
            "notice_telegram",
            "messages",
            "app_rule",
        ] {
            let (mut notices, id) = reader(&ctx, "@Test_42");
            let token = propose(&mut notices, &ctx, id);
            let mut denied = settings.clone();
            if flag == "app_rule" {
                denied["notice_rules"] = json!({"Telegram.Desktop":{"receive":false}});
            } else {
                denied[flag] = json!(false);
            }
            assert!(notices.authorize_chat(&context(&denied), token).is_none());
            assert!(notices.authorize_chat(&ctx, token).is_none());
            assert!(!notices.inbox.by_id(id).unwrap().unread);
        }
        let (mut notices, id) = reader(&ctx, "@Test_42");
        let token = propose(&mut notices, &ctx, id);
        notices.inbox.items[0].stamp.as_mut().unwrap().created += 1;
        assert!(notices.authorize_chat(&ctx, token).is_none());
        let token = propose(&mut notices, &ctx, id);
        notices.leaving(Page::Notifications);
        assert!(notices.authorize_chat(&ctx, token).is_none());
        assert!(!notices.inbox.by_id(id).unwrap().unread);
    }

    #[test]
    fn stale_cancelled_or_failed_handoffs_do_not_reopen_a_read_notice() {
        let settings = approved();
        let ctx = context(&settings);
        for result in [Outcome::Stale, Outcome::Cancelled, Outcome::Failed] {
            let (mut notices, id) = reader(&ctx, "@Test_42");
            let token = propose(&mut notices, &ctx, id);
            let launch = notices.authorize_chat(&ctx, token).unwrap();
            let checked = launch.attempt(
                |target| {
                    assert!(target.matches_title("@Test_42"));
                    assert!(!target.matches_title("@Test_42 "));
                    let mut other = target.stamp;
                    other.created += 1;
                    assert!(!target.matches(&notices.inbox.items[0].app, other));
                    if result == Outcome::Cancelled {
                        notices.leave_chat();
                    }
                    result != Outcome::Stale
                },
                |_| {
                    assert_eq!(result, Outcome::Failed);
                    false
                },
            );
            assert_eq!(checked, result);
            let effects = notices.finish_chat(&ctx, token, checked);
            assert!(!effects.iter().any(|e| matches!(e, Effect::Close)));
            assert!(!notices.inbox.by_id(id).unwrap().unread);
        }
    }

    #[test]
    fn opening_a_public_chat_after_reading_one_notice_leaves_the_other_unread() {
        let settings = approved();
        let ctx = context(&settings);
        let (mut notices, id) = reader(&ctx, "@Test_42");
        notices
            .inbox
            .push(item(2, "@Other_42"), &notices.policy, Instant::now(), true);
        assert_eq!(notices.inbox.unread(), 1);
        let token = propose(&mut notices, &ctx, id);
        let launch = notices.authorize_chat(&ctx, token).unwrap();
        assert!(notices.authorize_chat(&ctx, token).is_none());
        let result = launch.attempt(|_| true, |uri| uri == "tg://resolve?domain=Test_42");
        assert_eq!(result, Outcome::Opened);
        assert!(notices.finish_chat(&ctx, token + 1, result).is_empty());
        assert_eq!(notices.inbox.unread(), 1);
        // The external window may acquire focus before its result arrives.
        notices.leaving(Page::Notifications);
        assert!(!notices
            .finish_chat(&ctx, token, result)
            .iter()
            .any(|e| matches!(e, Effect::Close)));
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        assert_eq!(notices.inbox.unread(), 1);
        assert!(notices.finish_chat(&ctx, token, result).is_empty());
    }
}
