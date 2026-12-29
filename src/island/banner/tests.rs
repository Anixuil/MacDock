//! 仅使用合成通知，不创建窗口、不访问通知中心或真实邮箱。
use super::*;
use crate::island::{api::BannerKind, settings::Settings, state};
use std::time::Instant;

fn sample(id: u64) -> Banner {
    Banner {
        page: Page::Notifications,
        id,
        kind: BannerKind::WeChat,
        app_id: String::new(),
        window: None,
        app: "微信".into(),
        title: "林夏".into(),
        body: "我到楼下了，咖啡要冰的吗？".into(),
        count: 1,
        arrived: Instant::now(),
    }
}

fn model() -> Summary {
    state::summarize(&Settings::default(), &[], false)
}

#[test]
fn hover_reveals_only_the_current_preview_and_restores_the_source_on_leave() {
    let mut inline = Inline::default();
    let mut data = model();
    let mut banner = sample(7);
    let key = (banner.page, banner.id);
    inline.present(&mut data, &banner, PreviewMode::Hover, || None);
    assert_eq!(data.primary.as_ref().unwrap().title, banner.app);
    assert_eq!(
        inline.hold(key, false, true),
        Some(BannerAction::Hover(true))
    );
    inline.present(&mut data, &banner, PreviewMode::Hover, || {
        panic!("icon was already cached")
    });
    let caption = &data.primary.as_ref().unwrap().title;
    assert!(caption.contains(&banner.title) && caption.contains(&banner.body));
    assert_eq!(
        inline.hold(key, false, false),
        Some(BannerAction::Hover(false))
    );
    inline.present(&mut data, &banner, PreviewMode::Hover, || None);
    assert_eq!(data.primary.as_ref().unwrap().title, banner.app);
    banner.body = "第一行\r\n  第二行".into();
    inline.present(&mut data, &banner, PreviewMode::Direct, || None);
    assert!(data
        .primary
        .as_ref()
        .unwrap()
        .title
        .ends_with("第一行 第二行"));
    assert_eq!(Hit::of(&data, Part::Body), Some(Hit::Unread(7)));
}

#[test]
fn replacement_never_accepts_an_earlier_press_or_reuses_private_text() {
    let mut inline = Inline::default();
    let mut data = model();
    let old = sample(14);
    inline.present(&mut data, &old, PreviewMode::Direct, || None);
    let open = Hit::of(&data, Part::Body);
    assert_eq!(Hit::of(&data, Part::Dismiss), None);
    inline.hold((old.page, old.id), false, true);
    let new = sample(15);
    inline.present(&mut data, &new, PreviewMode::Hover, || None);
    assert_eq!(inline.pinned(), None);
    assert_ne!(Hit::of(&data, Part::Body), open);
    assert_eq!(Hit::of(&data, Part::Dismiss), None);
    assert_eq!(inline.hold((old.page, old.id), false, true), None);
    assert_eq!(data.primary.unwrap().title, new.app);
}

#[test]
fn changing_mode_and_revoking_access_clear_the_same_message_immediately() {
    for page in [Page::Mail, Page::Notifications] {
        let mut inline = Inline::default();
        let mut data = model();
        let mut banner = sample(9);
        banner.page = page;
        banner.count = 3;
        inline.present(&mut data, &banner, PreviewMode::Direct, || None);
        assert!(data.primary.as_ref().unwrap().title.contains(&banner.body));
        inline.hold((page, banner.id), true, true);
        inline.present(&mut data, &banner, PreviewMode::Icon, || None);
        assert_eq!(data.primary.as_ref().unwrap().title, banner.app);
        let preview = data.compact.preview.as_ref().unwrap();
        assert!(preview.icon_only);
        assert_eq!(preview.count, 3);
        banner.title = t(if page == Page::Mail {
            "New email"
        } else {
            "New notification"
        })
        .into();
        banner.body.clear();
        inline.present(&mut data, &banner, PreviewMode::Hover, || None);
        assert_eq!(data.primary.as_ref().unwrap().title, banner.app);
        inline.present(&mut data, &banner, PreviewMode::Direct, || None);
        assert_eq!(data.primary.as_ref().unwrap().title, banner.app);
    }
}

#[test]
fn hover_and_keyboard_focus_pause_once_and_release_together() {
    let mut inline = Inline::default();
    let mut data = model();
    let key = (Page::Notifications, 11);
    inline.present(&mut data, &sample(11), PreviewMode::Hover, || None);
    assert_eq!(
        inline.hold(key, false, true),
        Some(BannerAction::Hover(true))
    );
    assert_eq!(inline.hold(key, true, true), None);
    assert_eq!(inline.hold(key, false, false), None);
    assert_eq!(inline.pinned(), Some(key));
    assert_eq!(
        inline.hold(key, true, false),
        Some(BannerAction::Hover(false))
    );
    assert_eq!(inline.pinned(), None);
    assert_eq!(
        inline.hold(key, false, true),
        Some(BannerAction::Hover(true))
    );
    assert_eq!(inline.clear(), Some(key));
    assert_eq!(inline.hold(key, true, true), None);
}

#[test]
fn same_id_in_mail_and_notifications_has_distinct_hits_and_never_fakes_a_count() {
    let mut inline = Inline::default();
    let mut data = model();
    let mut banner = sample(24);
    banner.count = 0;
    inline.present(&mut data, &banner, PreviewMode::Icon, || None);
    assert_eq!(data.compact.preview.as_ref().unwrap().count, 0);
    let old = Hit::of(&data, Part::Body);
    banner.page = Page::Mail;
    banner.kind = BannerKind::Mail;
    banner.count = 2;
    inline.present(&mut data, &banner, PreviewMode::Hover, || None);
    assert_ne!(old, Hit::of(&data, Part::Body));
    assert_eq!(data.compact.preview.as_ref().unwrap().count, 2);
    assert_eq!(Hit::of(&data, Part::Tools), None);
    assert_eq!(Hit::of(&data, Part::Playback), None);
}

#[test]
fn unread_badge_outlives_private_previews_and_uses_the_global_count() {
    let mut inline = Inline::default();
    let mut data = model();
    let banner = sample(8);
    let mut unread = UnreadSummary {
        id: banner.id,
        app_id: banner.app_id.clone(),
        app: banner.app.clone(),
        icon: None,
        window: None,
        kind: banner.kind,
        count: 2,
        unknown: true,
    };
    inline.present_unread(&mut data, &unread, Some(&banner), PreviewMode::Direct, || None);
    assert!(data.primary.as_ref().unwrap().title.contains(&banner.body));
    let preview = data.compact.preview.as_ref().unwrap();
    assert_eq!(preview.count_label().as_deref(), Some("2+"));
    let image = preview.icon.clone().unwrap();
    inline.present_unread(&mut data, &unread, None, PreviewMode::Direct, || panic!("reused icon"));
    let preview = data.compact.preview.as_ref().unwrap();
    assert!(preview.icon_only && Arc::ptr_eq(&image, preview.icon.as_ref().unwrap()));
    assert!(!data.primary.as_ref().unwrap().title.contains(&banner.body));
    assert_eq!(Hit::of(&data, Part::Body), Some(Hit::Unread(8)));
    let resolved = Arc::new(paint::fallback(BannerKind::WeChat));
    unread.icon = Some(resolved.clone());
    inline.present_unread(&mut data, &unread, None, PreviewMode::Icon, || panic!("use resolved icon"));
    let icon = data.compact.preview.as_ref().unwrap().icon.as_ref().unwrap();
    assert!(Arc::ptr_eq(icon, &resolved));
    unread.icon = None;
    unread.id = 6;
    unread.app = "QQ".into();
    unread.kind = BannerKind::QQ;
    unread.unknown = false;
    inline.present_unread(&mut data, &unread, Some(&banner), PreviewMode::Direct, || None);
    let preview = data.compact.preview.as_ref().unwrap();
    assert!(preview.icon_only && !Arc::ptr_eq(&image, preview.icon.as_ref().unwrap()));
    assert_eq!(preview.count_label().as_deref(), Some("2"));
    assert_eq!(Hit::of(&data, Part::Body), Some(Hit::Unread(6)));
    assert!(data.primary.as_ref().unwrap().title.starts_with("QQ"));
}

#[test]
fn urgent_status_keeps_the_unread_source_without_showing_the_message_body() {
    let mut inline = Inline::default();
    let banner = sample(42);
    let unread = UnreadSummary {
        id: banner.id,
        app_id: banner.app_id.clone(),
        app: banner.app.clone(),
        icon: None,
        window: None,
        kind: banner.kind,
        count: 2,
        unknown: true,
    };
    for (page, priority) in [(Page::Approvals, 100), (Page::Capture, 80), (Page::Agents, 80)] {
        let mut data = model();
        let status = Activity::new(page, priority, "Action required", 1);
        data.primary = Some(status.clone());
        inline.present_unread(&mut data, &unread, Some(&banner), PreviewMode::Direct, || None);
        assert_eq!(data.compact.status.as_ref(), Some(&status));
        assert_eq!(Hit::of(&data, Part::Body), Some(Hit::Unread(42)));
        assert_eq!(Hit::of(&data, Part::Status), Some(Hit::Status(page)));
        let visible = data.compact.preview.unwrap();
        assert!(visible.icon_only && visible.count_label().as_deref() == Some("2+"));
        assert!(!data.primary.unwrap().title.contains(&banner.body));
    }
}

#[test]
fn synthetic_sources_have_nonempty_icons_without_a_running_dock() {
    use BannerKind::*;
    for kind in [WeChat, QQ, Telegram, Mail, WeCom, DingTalk, Feishu, Other] {
        let icon = paint::fallback(kind);
        assert!(icon.pixels().iter().any(|px| px.alpha() > 0));
        assert!(icon.pixels().iter().any(|px| px.alpha() == 0));
    }
}
