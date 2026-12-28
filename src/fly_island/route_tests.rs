//! 在同一面板中往返，验证上一页的鼠标、焦点和辅助功能标识不会落到新控件上。
//! 只借用设置的内存草稿和合成行，不创建窗口或调用任何数据源。
use super::*;
use crate::island::{
    api::{Effect, Quota},
    motion::with_time,
    state::{tool_order, TOOLS},
};
use std::time::{Duration, Instant};

fn rows(page: Page, prefs: &settings::Settings) -> Vec<Row> {
    match page {
        Page::Home => vec![],
        Page::Diagnostics => vec![Row::text("200%"), Row::buttons([(1, "Copy status")])],
        p if p.is_setting() => prefs.rows(p),
        Page::Music => {
            crate::island::media::sample_rows(tiny_skia::Pixmap::new(36, 24).unwrap().into(), &prefs.values)
        }
        Page::Approvals => vec![
            Row::Verbatim {
                caption: "Input".into(),
                text: "Example".into(),
            },
            Row::buttons([(901, "Return"), (902, "Deny")]),
        ],
        Page::Quotas => vec![Row::Quotas(vec![Quota {
            id: 91,
            source: "Sample".into(),
            period: "Weekly".into(),
            remaining: 0.72,
        }])],
        Page::Calendar => vec![
            Row::heading("2027-01"),
            Row::buttons((1..=7).map(|i| (i, i.to_string()))),
        ],
        Page::Countdown | Page::Focus => vec![Row::progress("12:00", 0.48), Row::buttons([(91, "Pause")])],
        Page::Devices => vec![
            Row::toggle(91, "Battery", true),
            Row::BatteryHistory(vec![(5, 40, false), (0, 39, false)]),
        ],
        Page::Clipboard | Page::Capture => vec![Row::Image {
            id: 91,
            image: tiny_skia::Pixmap::new(28, 24).unwrap().into(),
            height: 64.,
        }],
        Page::Notes | Page::Translate => vec![Row::text("合成文本"), Row::buttons([(91, "Edit")])],
        Page::Tasks => vec![Row::toggle(91, "Example task", false)],
        Page::Mail | Page::Notifications => vec![Row::item(91, "Example subject", "Unread")],
        Page::Storage | Page::Shelf => vec![Row::item(91, "Sample.txt", "1 KiB")],
        Page::Weather => vec![Row::item(91, "Example city", "12 °C")],
        _ => vec![Row::item(91, page.label(), "Example")],
    }
}

fn run_route(page: Page) {
    let mut prefs = settings::Settings::default();
    prefs.values = serde_json::json!({"enabled":true,"guide":"completed","music":true,"music_cover":true,"panel_material":0});
    prefs.begin();
    let tool = TOOLS.contains(&page);
    let origin = if tool || matches!(page, Page::Search | Page::Settings) {
        Page::Home
    } else {
        Page::Settings
    };
    let mut view = View::new(origin, Opening::Manual, false);
    view.options = prefs.values.clone();
    view.tools = tool_order(&view.options);
    view.rows = rows(origin, &prefs);
    let mut panel = IslandPanel::new(Rc::new(RefCell::new(view)));
    let start = Instant::now();
    let frame = |p: &mut IslandPanel, ms: u64| {
        with_time(start + Duration::from_millis(ms), || {
            let (_, hits) = crate::flyout::control_preview(p, 0.65);
            assert_eq!(p.targets.len(), p.inputs.bindings.len(), "{page:?} at {ms}");
            assert!(
                hits.iter().all(|h| h.id > 0 && h.id as usize <= p.targets.len()),
                "{page:?} at {ms}"
            );
            if p.inputs.hidden_body {
                assert!(
                    hits.iter().all(|h| h.id as usize <= p.first_content),
                    "{page:?} at {ms}"
                );
            }
        });
    };
    frame(&mut panel, 0);
    let scroll = 37.;
    let anchor = panel.island_anchor(scroll);
    let source = panel
        .targets
        .iter()
        .enumerate()
        .find_map(|(i, target)| {
            let matches = match target {
                Target::Open(p) => *p == page && (!tool || i >= panel.first_content),
                Target::Invoke(Action::Click(id)) if origin == Page::Settings => {
                    matches!(prefs.act(origin,Action::Click(*id)).as_slice(),[Effect::Open(p)] if *p==page)
                }
                _ => false,
            };
            matches.then_some(i)
        })
        .unwrap_or_else(|| panic!("missing entry for {page:?}"));
    let enter = |p: &mut IslandPanel| {
        if tool {
            assert!(p.preview_open_tool(page, scroll), "{page:?}");
        } else {
            p.accessible_action(p.inputs.bindings[source].access, false);
            let mut v = p.view.borrow_mut();
            assert!(v.intent.take().is_some(), "{page:?}");
            v.navigate(page, scroll);
        }
        p.view.borrow_mut().rows = rows(page, &prefs);
    };
    let back = |p: &mut IslandPanel| {
        p.escape();
        let mut v = p.view.borrow_mut();
        assert!(matches!(v.intent.take(), Some(Target::Back)), "{page:?}");
        assert_eq!(v.back(), Some(scroll), "{page:?}");
        assert_eq!(v.page, origin);
        v.rows = rows(origin, &prefs);
    };

    // 进入尚未结束就返回。松开旧行的鼠标，或投递迟到的 UIA 操作，都不能打开其它页。
    enter(&mut panel);
    frame(&mut panel, 1);
    frame(&mut panel, 132);
    assert!(panel.animating() && !panel.inputs.hidden_body, "{page:?}");
    let row = panel.first_content;
    let old_access = panel.inputs.bindings[row].access;
    let id = row as u32 + 1;
    panel.focus = Some(row);
    panel.pressed = Some((id, POINT::default(), panel.targets[row].clone()));
    back(&mut panel);
    frame(&mut panel, 135);
    assert!(panel.pressed.is_none() && panel.scrub.is_none(), "{page:?}");
    panel.click(id, 0.5);
    panel.accessible_action(old_access, false);
    assert!(panel.view.borrow().intent.is_none(), "{page:?}");
    if origin == Page::Home {
        assert_eq!(panel.focus, Some(source), "{page:?}");
    }

    // 返回尚未结束就再次打开同一个对象。编号相同也不得继承第一次进入时的操作权限。
    frame(&mut panel, 300);
    assert!(panel.animating() && !panel.inputs.hidden_body, "{page:?}");
    enter(&mut panel);
    frame(&mut panel, 302);
    frame(&mut panel, 850);
    assert_eq!(panel.view.borrow().page, page);
    assert!(
        !panel.animating() && panel.animation_deadline().is_none(),
        "{page:?}"
    );
    assert_ne!(panel.inputs.bindings[panel.first_content].access, old_access);
    panel.accessible_action(old_access, false);
    assert!(panel.view.borrow().intent.is_none(), "{page:?}");
    back(&mut panel);
    frame(&mut panel, 855);
    frame(&mut panel, 1355);
    assert!(panel.view.borrow().stack.is_empty());
    assert_eq!(panel.island_anchor(scroll), anchor, "{page:?}");
    if origin == Page::Home {
        assert_eq!(panel.focus, Some(source), "{page:?}");
    }
    assert!(
        !panel.animating() && !panel.island_reflow() && panel.animation_deadline().is_none(),
        "{page:?}"
    );
}

#[test]
fn every_home_tile_can_reverse_reopen_and_return_without_stale_actions() {
    assert_eq!(TOOLS.len(), 20);
    for &page in TOOLS {
        run_route(page);
    }
}

#[test]
fn settings_and_auxiliary_routes_can_reverse_before_the_previous_transition_finishes() {
    for page in [
        Page::Settings,
        Page::Wizard,
        Page::Appearance,
        Page::Permissions,
        Page::Shortcuts,
        Page::Diagnostics,
        Page::Search,
    ] {
        run_route(page);
    }
}
