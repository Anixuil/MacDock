//! Synthetic control snapshots only. No windows, native media sessions, files or clipboard.
use super::*;
use crate::{
    flyout::{control_preview, pointer_preview},
    island::{motion::with_time, state::tool_order},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn create(page: Page, rows: Vec<Row>) -> IslandPanel {
    let mut view = View::new(page, Opening::Manual, false);
    view.options = serde_json::json!({"panel_material":0,"enabled":true});
    view.tools = tool_order(&view.options);
    view.rows = rows;
    IslandPanel::new(Rc::new(RefCell::new(view)))
}
fn draw(panel: &mut IslandPanel, now: Instant) -> tiny_skia::Pixmap {
    with_time(now, || control_preview(panel, 1.).0)
}
fn arm(panel: &mut IslandPanel, index: usize) {
    panel.pressed = Some((index as u32 + 1, POINT::default(), panel.targets[index].clone()));
}
fn after(now: Instant, ms: u64) -> Instant {
    now + Duration::from_millis(ms)
}

#[test]
fn identical_attachment_ids_in_different_messages_cannot_receive_a_stale_click_or_focus() {
    let start = Instant::now();
    let mut panel = create(
        Page::Mail,
        vec![Row::text("Message A"), Row::item(9, "Report.txt", "Attachment")],
    );
    draw(&mut panel, start);
    let button = panel.first_content;
    let access = panel.inputs.bindings[button].access;
    panel.focus = Some(button);
    arm(&mut panel, button);
    panel.view.borrow_mut().rows[0] = Row::text("Message B");
    draw(&mut panel, after(start, 12));
    assert!(panel.pressed.is_none() && panel.focus.is_none());
    assert_ne!(panel.inputs.bindings[button].access, access);
    panel.click(button as u32 + 1, 0.5);
    panel.accessible_action(access, false);
    assert!(panel.view.borrow().intent.is_none());
}

#[test]
fn changed_object_before_the_next_paint_cannot_receive_the_old_command() {
    let mut panel = create(Page::Clipboard, vec![Row::item(900, "Object A", "Copy")]);
    draw(&mut panel, Instant::now());
    let i = panel.first_content;
    arm(&mut panel, i);
    panel.view.borrow_mut().rows[0] = Row::item(900, "Object B", "Copy");
    panel.click(i as u32 + 1, 0.1);
    assert!(panel.view.borrow().intent.is_none());
}

#[test]
fn the_first_frame_of_an_insertion_cannot_cover_a_retained_hit_target() {
    let at = Instant::now();
    let mut panel = create(Page::Links, vec![Row::item(5, "Original", "Open")]);
    draw(&mut panel, at);
    panel
        .view
        .borrow_mut()
        .rows
        .insert(0, Row::item(12, "Added", "Open"));
    let (_, spots) = with_time(after(at, 1), || control_preview(&mut panel, 1.));
    let new_id = panel.first_content as u32 + 1;
    assert!(!spots.iter().any(|s| s.id == new_id));
    assert!(spots.iter().any(|s| s.id == new_id + 1));
    let (_, spots) = with_time(after(at, 73), || control_preview(&mut panel, 1.));
    let a = spots.iter().find(|s| s.id == new_id).unwrap();
    let b = spots.iter().find(|s| s.id == new_id + 1).unwrap();
    assert!(a.y + a.h <= b.y + 0.01);
    draw(&mut panel, after(at, 390));
    assert!(!panel.animating());
}

#[test]
fn a_batch_insert_and_a_translation_result_reserve_their_actual_space() {
    let at = Instant::now();
    let mut list = create(
        Page::Links,
        (0..14).map(|i| Row::item(i, "Old", "Open")).collect(),
    );
    draw(&mut list, at);
    list.view.borrow_mut().rows.splice(
        2..2,
        [
            Row::item(80, "One", "Open"),
            Row::item(81, "Two", ""),
            Row::item(82, "Three", "Open"),
        ],
    );
    let height = draw(&mut list, after(at, 1)).height();
    for ms in [14, 32, 60, 88, 105, 164, 240] {
        let (pm, hits) = with_time(after(at, ms), || control_preview(&mut list, 1.));
        assert_eq!(pm.height(), height);
        let rows = hits
            .iter()
            .filter(|s| s.id as usize > list.first_content)
            .collect::<Vec<_>>();
        assert!(
            rows.windows(2).all(|p| p[0].y + p[0].h <= p[1].y + 0.02),
            "overlap at {ms} ms"
        );
    }
    let mut panel = create(
        Page::Translate,
        vec![Row::text("Pending"), Row::buttons([(11, "Copy")])],
    );
    draw(&mut panel, at);
    panel.view.borrow_mut().rows[0] = Row::text("Line A\nLine B\nLine C\nLine D\nLine E\nLine F");
    draw(&mut panel, after(at, 1));
    for ms in [30, 60, 95, 200, 350] {
        let (_, hits) = with_time(after(at, ms), || control_preview(&mut panel, 1.));
        let (top, h, _) = &panel.descriptions[0];
        let action = hits.iter().find(|s| s.id as usize > panel.first_content).unwrap();
        assert!(
            action.y >= top + h - 0.01,
            "action crossed the submitted text at {ms} ms"
        );
    }
}

#[test]
fn the_flying_music_title_never_shares_its_path_with_the_song_or_other_tiles() {
    let start = Instant::now();
    let mut panel = create(Page::Home, Vec::new());
    draw(&mut panel, start);
    assert!(panel.preview_open_tool(Page::Music, 0.));
    panel.view.borrow_mut().rows = vec![track(8, Arc::new(tiny_skia::Pixmap::new(20, 20).unwrap()))];
    for (ms, opening) in [(1, true), (350, false)] {
        if !opening {
            panel.view.borrow_mut().back();
        }
        draw(&mut panel, after(start, ms));
        let (_, hits) = with_time(after(start, ms + 42), || control_preview(&mut panel, 1.));
        assert!(panel.navigation.active() && panel.inputs.hidden_body);
        assert_eq!(panel.navigation.reveal(&panel.motion), 0.);
        assert!(hits.iter().all(|s| s.id as usize <= panel.first_content));
        let (_, hits) = with_time(after(start, ms + 280), || control_preview(&mut panel, 1.));
        assert!(!panel.inputs.hidden_body && !panel.navigation.active());
        assert!(hits.iter().any(|s| s.id as usize > panel.first_content));
    }
}

#[test]
fn keyboard_reorder_tracks_the_focused_tool_until_its_new_row_settles() {
    for reduced in [false, true] {
        let at = Instant::now();
        let mut panel = create(Page::Home, Vec::new());
        panel.view.borrow_mut().options["motion_off"] = reduced.into();
        draw(&mut panel, at);
        let first = panel.first_content;
        let columns = panel.tool_columns;
        let original = panel.ranges[first];
        let destination = panel.ranges[first + columns];
        panel.focus = Some(first);
        assert!(panel.tool_arrow(0x28, true));
        // 主循环处理调序前可能先绘制一次旧位置。
        assert_eq!(panel.island_reorder_focus(), Some(original));
        {
            let mut v = panel.view.borrow_mut();
            let Some(Target::Reorder(page, index)) = v.intent.take() else {
                panic!("missing keyboard reorder")
            };
            assert_eq!(index, columns);
            assert_eq!(v.tools.remove(0), page);
            v.tools.insert(index, page);
        }
        draw(&mut panel, after(at, 1));
        assert_eq!(panel.focus, Some(first + columns));
        if panel.motion.enabled {
            assert_eq!(panel.island_reorder_focus(), Some(original));
            draw(&mut panel, after(at, 48));
            let (middle, _) = panel.island_reorder_focus().unwrap();
            assert!(original.0 < middle && middle < destination.0);
            draw(&mut panel, after(at, 500));
        }
        assert_eq!(panel.island_reorder_focus(), Some(destination));
        assert_eq!(panel.island_reorder_focus(), None);
        assert!(panel.tool_arrow(0x26, true));
        assert!(matches!(
            panel.view.borrow_mut().intent.take(),
            Some(Target::Reorder(Page::Agents, 0))
        ));
        panel.island_cancel_input();
        assert_eq!(panel.island_reorder_focus(), None);
    }
}

#[test]
fn subpixel_timer_ticks_are_idle_and_charts_follow_the_current_value() {
    let start = Instant::now();
    let mut panel = create(Page::Countdown, vec![Row::progress("Day", 0.3)]);
    draw(&mut panel, start);
    panel.view.borrow_mut().rows[0] = Row::progress("Day", 0.30001);
    draw(&mut panel, after(start, 30));
    assert!(!panel.animating());
    panel.view.borrow_mut().rows[0] = Row::progress("Day", 0.9);
    draw(&mut panel, after(start, 60));
    assert!(panel.animating() && !panel.island_reflow());
    draw(&mut panel, after(start, 360));
    assert!(!panel.animating());
}

#[test]
fn compact_tool_menu_hands_off_and_recovers_focus_across_width_changes() {
    let start = Instant::now();
    let mut panel = create(Page::Home, vec![]);
    draw(&mut panel, start);
    let menu_width = panel.width();
    let tile = panel.first_content + 1;
    assert!(panel.preview_open_tool(Page::Music, 34.));
    draw(&mut panel, after(start, 10));
    assert!(panel.width() > menu_width);
    assert!(panel.navigation.active());
    draw(&mut panel, after(start, 50));
    assert_eq!(panel.view.borrow_mut().back(), Some(34.));
    draw(&mut panel, after(start, 60));
    assert_eq!(panel.width(), menu_width);
    assert_eq!(panel.focus, Some(tile));
    assert!(panel.navigation.active());
    draw(&mut panel, after(start, 500));
    assert!(!panel.animating());
    assert_eq!(panel.focus, Some(tile));
}

#[test]
fn repeated_measure_and_paint_do_not_restart_controls_and_reduced_motion_settles_immediately() {
    let start = Instant::now();
    let mut panel = create(Page::Appearance, vec![Row::toggle(600, "Motion", false)]);
    draw(&mut panel, start);
    panel.view.borrow_mut().rows[0] = Row::toggle(600, "Motion", true);
    let first = draw(&mut panel, after(start, 1));
    assert!(panel.animating());
    let middle = draw(&mut panel, after(start, 40));
    let again = draw(&mut panel, after(start, 40));
    assert_ne!(first.data(), middle.data());
    assert_eq!(middle.data(), again.data());
    let end = draw(&mut panel, after(start, 300));
    assert_ne!(middle.data(), end.data());
    assert!(!panel.animating());
    panel.view.borrow_mut().options["motion_off"] = true.into();
    panel.view.borrow_mut().rows[0] = Row::toggle(600, "Motion", false);
    draw(&mut panel, after(start, 310));
    assert!(!panel.animating() && !panel.motion());
    assert!(panel.island_hero().is_none());
}

#[test]
fn moving_rows_keep_the_live_anchor_and_drop_removed_targets() {
    let start = Instant::now();
    let mut panel = create(
        Page::Links,
        vec![Row::item(55, "A", "example"), Row::item(77, "B", "example")],
    );
    draw(&mut panel, start);
    let index = panel.first_content + 1;
    let prior = panel.inputs.bindings[index];
    let (key, y) = panel.island_anchor(panel.ranges[index].0).unwrap();
    panel.focus = Some(index);
    panel.view.borrow_mut().rows.remove(0);
    draw(&mut panel, after(start, 10));
    assert_eq!(panel.island_y(key), Some(y));
    assert_eq!(panel.focus, Some(index - 1));
    assert_eq!(panel.inputs.bindings[index - 1].access, prior.access);
    assert!(panel.island_reflow());
    let _ = draw(&mut panel, after(start, 55));
    let middle = panel.island_y(key).unwrap();
    draw(&mut panel, after(start, 500));
    assert!(panel.island_y(key).unwrap() < middle && middle < y);
    assert!(!panel.animating());
}

fn track(key: u64, image: Arc<tiny_skia::Pixmap>) -> Row {
    Row::NowPlaying(Box::new(TrackCard {
        key,
        title: "Sample track".into(),
        subtitle: "Artist".into(),
        playing: true,
        buttons: [Some(1), Some(2), Some(3)],
        art: Some(image),
    }))
}

#[test]
fn only_current_track_endpoints_are_masked_and_private_images_do_not_survive_revocation() {
    let start = Instant::now();
    let mut image = tiny_skia::Pixmap::new(32, 32).unwrap();
    image.fill(tiny_skia::Color::from_rgba8(34, 178, 90, 255));
    let image = Arc::new(image);
    let mut panel = create(Page::Music, vec![track(42, image.clone())]);
    let normal = draw(&mut panel, start);
    let hero = panel.island_hero().unwrap();
    assert_eq!(hero.key, 42);
    assert_eq!(hero.cover.as_ref().unwrap().side, 106.);
    assert_eq!(hero.title.as_ref().unwrap().px, 17.);
    drop(hero);
    panel.island_handoff(Mask {
        cover: true,
        title: true,
    });
    let masked = draw(&mut panel, start);
    assert_ne!(normal.data(), masked.data());
    assert_eq!(panel.island_hero().unwrap().key, 42);
    panel.view.borrow_mut().rows[0] = track(43, image.clone());
    assert!(panel.island_hero().is_none());
    draw(&mut panel, after(start, 250));
    let current = draw(&mut panel, after(start, 600));
    assert_eq!(current.data(), normal.data());
    assert_eq!(panel.island_hero().unwrap().key, 43);
    panel.view.borrow_mut().rows.clear();
    draw(&mut panel, after(start, 650));
    assert!(panel.island_hero().is_none());
    assert_eq!(Arc::strong_count(&image), 1);
}

#[test]
fn a_first_frame_mask_survives_remeasurement_without_starting_an_inner_entrance() {
    let at = Instant::now();
    let image = Arc::new(tiny_skia::Pixmap::new(28, 28).unwrap());
    let mut panel = create(Page::Music, vec![track(33, image)]);
    let mask = Mask {
        cover: true,
        title: true,
    };
    panel.island_handoff(mask);
    let frame = draw(&mut panel, at);
    assert!(!panel.animating());
    assert_eq!(panel.island_hero().unwrap().key, 33);
    panel.view.borrow_mut().revision += 1;
    let measured = draw(&mut panel, at);
    assert_eq!(frame.data(), measured.data());
    panel.island_handoff(mask);
    assert_eq!(frame.data(), draw(&mut panel, after(at, 110)).data());
    panel.island_handoff(Mask::default());
    assert_ne!(frame.data(), draw(&mut panel, after(at, 110)).data());
    assert!(!panel.animating());
}

#[test]
fn extra_window_retains_material_and_cancels_pointer_state_on_reconfiguration() {
    let start = Instant::now();
    let mut panel = create(Page::Clipboard, vec![Row::item(194, "Example", "Copy")]);
    {
        let mut view = panel.view.borrow_mut();
        view.detached = true;
        view.options["panel_material"] = 2.into();
        view.options["clipboard"] = true.into();
    }
    let (_, spots) = with_time(start, || control_preview(&mut panel, 1.25));
    assert!(panel.island_style().unwrap().uses_backdrop());
    let item = spots.last().unwrap();
    arm(&mut panel, item.id as usize - 1);
    with_time(after(start, 5), || {
        pointer_preview(
            &mut panel,
            1.25,
            Some((item.x + 10., item.y + 12.)),
            Some(item.id),
        )
    });
    assert!(panel.animating());
    panel.island_cancel_input();
    panel.click(item.id, 0.5);
    assert!(panel.view.borrow().intent.is_none());
    panel.view.borrow_mut().options["clipboard"] = false.into();
    panel.view.borrow_mut().rows.clear();
    with_time(after(start, 20), || control_preview(&mut panel, 2.));
    assert!(!panel.animating());
    assert!(panel.labels.iter().all(|(name, _)| !name.contains("Example")));
}

#[test]
fn text_ranges_are_reused_and_dropped_when_the_reader_changes() {
    let mut panel = create(
        Page::Approvals,
        vec![
            Row::Verbatim {
                caption: "Command".into(),
                text: "  a   b\n\n  命令".into(),
            },
            Row::Text("中文字符\n\nSynthetic input".to_string()),
        ],
    );
    let at = Instant::now();
    draw(&mut panel, at);
    assert_eq!(panel.wrapping.len(), 2);
    assert!(panel.descriptions.iter().any(|line| line.2 == "  a   b"));
    draw(&mut panel, at);
    assert_eq!(panel.wrapping.len(), 2);
    panel.view.borrow_mut().rows.clear();
    draw(&mut panel, after(at, 10));
    assert_eq!(panel.wrapping.len(), 0);
    assert!(panel.descriptions.is_empty());
}

#[test]
fn wizard_and_reader_have_direction_but_a_clock_tick_does_not_reopen_the_page() {
    let start = Instant::now();
    let mut panel = create(Page::Wizard, vec![Row::text("One")]);
    draw(&mut panel, start);
    panel.view.borrow_mut().step = 1;
    draw(&mut panel, after(start, 10));
    assert!(panel.motion.shift() > 0.);
    panel.view.borrow_mut().step = 0;
    draw(&mut panel, after(start, 45));
    assert!(panel.motion.shift() < 0.);
    panel.view.borrow_mut().navigate(Page::Countdown, 0.);
    draw(&mut panel, after(start, 70));
    draw(&mut panel, after(start, 500));
    panel.view.borrow_mut().rows[0] = Row::text("13:54:29");
    draw(&mut panel, after(start, 1000));
    assert!(!panel.motion.transitioning());
    assert!(!panel.animating());
    panel.view.borrow_mut().page_scroll.push((Page::Countdown, 111.));
    draw(&mut panel, after(start, 1010));
    assert!(panel.motion.transitioning());
}

#[test]
fn a_live_approval_keeps_keyboard_focus_across_countdown_ticks_but_not_a_changed_command() {
    let start = Instant::now();
    let mut panel = create(
        Page::Approvals,
        vec![
            Row::text("60 s"),
            Row::Verbatim {
                caption: "Input".into(),
                text: "test A".into(),
            },
            Row::buttons([(1201, "Allow once"), (1202, "Deny")]),
        ],
    );
    draw(&mut panel, start);
    let index = panel.first_content;
    panel.focus = Some(index);
    arm(&mut panel, index);
    panel.view.borrow_mut().rows[0] = Row::text("59 s");
    draw(&mut panel, after(start, 1000));
    assert_eq!(panel.focus, Some(index));
    assert!(panel.pressed.is_some());
    panel.view.borrow_mut().rows[1] = Row::Verbatim {
        caption: "Input".into(),
        text: "test B".into(),
    };
    draw(&mut panel, after(start, 1100));
    assert!(panel.focus.is_none() && panel.pressed.is_none());
}

#[test]
fn all_page_routes_and_control_variants_settle_at_rest() {
    use crate::island::{api::Quota, state::TOOLS};
    let mut pages = vec![
        Page::Home,
        Page::Settings,
        Page::Wizard,
        Page::Appearance,
        Page::Permissions,
        Page::Shortcuts,
        Page::Diagnostics,
        Page::Search,
    ];
    pages.extend_from_slice(TOOLS);
    assert_eq!(
        pages
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        28
    );
    let start = Instant::now();
    let image = Arc::new(tiny_skia::Pixmap::new(18, 20).unwrap());
    let mut panel = create(Page::Home, vec![]);
    for (i, page) in pages.into_iter().enumerate() {
        let rows = match page {
            Page::Music => vec![
                track(331, image.clone()),
                Row::Timeline {
                    track: 1,
                    position_ms: 3000,
                    duration_ms: 145000,
                    seek: true,
                },
            ],
            Page::Approvals => vec![Row::Verbatim {
                caption: "Input".into(),
                text: "Demo ".into(),
            }],
            Page::Quotas => vec![Row::Quotas(vec![Quota {
                id: 1,
                source: "Local".into(),
                period: "A".into(),
                remaining: 0.41,
            }])],
            Page::Devices => vec![Row::BatteryHistory(vec![
                (10, 60, false),
                (5, 58, false),
                (0, 59, true),
            ])],
            Page::Calendar => vec![
                Row::heading("2027-03"),
                Row::buttons((0..7).map(|j| (j, if j == 0 { String::new() } else { j.to_string() }))),
            ],
            Page::Clipboard => vec![Row::Image {
                id: 3,
                image: image.clone(),
                height: 120.,
            }],
            Page::Tasks => vec![
                Row::progress("Tasks", 0.6),
                Row::item(44, "Example task", "Active"),
            ],
            _ => vec![
                Row::heading(page.label()),
                Row::text("Sample"),
                Row::toggle(7, "Option", true),
            ],
        };
        {
            let mut view = panel.view.borrow_mut();
            view.navigate(page, 0.);
            view.rows = rows;
        }
        let now = after(start, 600 * i as u64);
        with_time(now, || control_preview(&mut panel, 0.8));
        let (_, hits) = with_time(after(now, 500), || control_preview(&mut panel, 0.8));
        assert!(!panel.animating(), "{:?} retained a running animation", page);
        assert_eq!(hits.len(), panel.targets.len(), "{page:?}");
        assert!(hits
            .iter()
            .all(|s| s.x.is_finite() && s.y.is_finite() && s.w > 0. && s.h > 0.));
    }
}

#[test]
fn an_already_open_window_cannot_start_the_approval_delay_during_page_entry() {
    for opening in [Opening::Manual, Opening::Request] {
        let t = Instant::now();
        let mut panel = create(Page::Home, vec![]);
        draw(&mut panel, t);
        {
            let mut v = panel.view.borrow_mut();
            v.navigate(Page::Approvals, 0.);
            v.opening = opening;
            v.rows = vec![Row::buttons([(901, "Return"), (902, "Deny")])];
        }
        draw(&mut panel, after(t, 12));
        assert_eq!(panel.island_body_opacity() >= 0.95, opening == Opening::Request);
        draw(&mut panel, after(t, 280));
        assert_eq!(panel.island_body_opacity(), 1.);
    }
}
