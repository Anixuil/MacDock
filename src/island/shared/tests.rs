//! Synthetic fills, local GDI text and (in one test only) a hidden window.
//! No desktop capture, player discovery or input injection.
use super::*;
use tiny_skia::Color;

fn art(w: u32, h: u32) -> Arc<Pixmap> {
    let mut image = Pixmap::new(w, h).unwrap();
    image.fill(Color::from_rgba8(35, 83, 170, 255));
    Arc::new(image)
}

fn covers(image: Arc<Pixmap>) -> (Hero, Hero) {
    let from = Hero {
        key: 7,
        cover: Some(Cover {
            image: image.clone(),
            x: -96.,
            y: -55.,
            side: 16.,
            radius: 4.,
        }),
        title: None,
    };
    let to = Hero {
        key: 7,
        cover: Some(Cover {
            image,
            x: -74.,
            y: -34.,
            side: 48.,
            radius: 11.,
        }),
        title: None,
    };
    (from, to)
}

fn title() -> Title {
    Title {
        text: "Test 12345".into(),
        x: 32.,
        cy: 24.,
        width: 140.,
        px: 12.,
        ink: [230, 50, 30],
    }
}

fn alpha(pm: &Pixmap, x: u32, y: u32) -> u8 {
    pm.data()[((y * pm.width() + x) * 4 + 3) as usize]
}

#[test]
fn transform_scales_geometry_before_applying_negative_monitor_origin() {
    let (mut first, _) = covers(art(12, 12));
    first.title = Some(title());
    let moved = first.transform(1.5, -2000., -60.);
    let c = moved.cover.unwrap();
    assert_eq!((c.x, c.y, c.side), (-2144., -142.5, 24.));
    assert!(Arc::ptr_eq(&c.image, &first.cover.as_ref().unwrap().image));
    let text = moved.title.unwrap();
    assert_eq!((text.x, text.cy, text.px, text.width), (-1952., -24., 18., 210.));
    assert_eq!(first.key, moved.key);
    assert_eq!(first.transform(f32::NAN, 0., 0.).key, 0);
}

#[test]
fn key_and_content_must_match_independently_for_each_mask() {
    let (mut a, mut b) = covers(art(32, 32));
    let mut overlay = Overlay::default();
    b.cover.as_mut().unwrap().image = art(32, 32);
    a.title = Some(title());
    b.title = Some(Title {
        text: "Test 12345 ".into(),
        ..title()
    });
    let mask = overlay.prepare_offscreen(a.clone(), b.clone());
    assert_eq!(
        mask,
        Mask {
            cover: true,
            title: false
        }
    );
    let mut other = (*art(32, 32)).clone();
    other.data_mut()[0] += 1;
    b.cover.as_mut().unwrap().image = Arc::new(other);
    b.title = Some(title());
    let mask = overlay.prepare_offscreen(a.clone(), b.clone());
    assert_eq!(
        mask,
        Mask {
            cover: false,
            title: true
        }
    );
    b.key = 8;
    assert!(!overlay.prepare_offscreen(a.clone(), b.clone()).any());
    assert!(!overlay.active());
    a.key = 0;
    b.key = 0;
    assert!(!overlay.prepare_offscreen(a, b).any());
}

#[test]
fn cover_preserves_aspect_ratio_rounding_and_reverses_on_the_same_pixels() {
    // Only the centre square is opaque. Stretching the image would leave
    // wide transparent bands on either side instead of a full square.
    let mut image = (*art(32, 16)).clone();
    for (i, pixel) in image.data_mut().chunks_exact_mut(4).enumerate() {
        if !(8..24).contains(&(i % 32)) {
            pixel.fill(0);
        }
    }
    let (a, b) = covers(Arc::new(image));
    let mut layer = Overlay::default();
    assert!(layer.prepare_offscreen(a, b).cover);
    let render = |p| {
        let mut pm = Pixmap::new(128, 96).unwrap();
        assert!(layer.paint_at(&mut pm.as_mut(), p, (-100, -60)));
        pm
    };
    let start = render(0.);
    assert_eq!(alpha(&start, 4, 5), 0);
    assert_eq!(alpha(&start, 6, 13), 255);
    assert_eq!(alpha(&start, 12, 13), 255);
    let through = render(0.4);
    let end = render(1.);
    assert_eq!(alpha(&end, 26, 26), 0);
    assert_eq!(alpha(&end, 50, 27), 255);
    assert_eq!(alpha(&end, 50, 50), 255);
    assert_eq!(alpha(&end, 12, 13), 0);
    assert_eq!(through.data(), render(0.4).data());
    assert_eq!(start.data(), render(0.).data());
    assert_eq!(render(2.).data(), render(MAX_PROGRESS).data());
}

#[test]
fn title_handoff_renders_one_premultiplied_run_in_the_requested_ink() {
    let a = Hero {
        key: 1,
        cover: None,
        title: Some(Title {
            width: 45.,
            ..title()
        }),
    };
    let b = Hero {
        key: 1,
        cover: None,
        title: Some(Title {
            x: 56.,
            cy: 90.,
            px: 24.,
            width: 268.,
            ink: [30, 50, 230],
            ..title()
        }),
    };
    let mut overlay = Overlay::default();
    assert!(overlay.prepare_offscreen(a, b).title);
    for p in [0., 0.5, 1., 0.5, 0.] {
        let mut pm = Pixmap::new(360, 128).unwrap();
        assert!(overlay.paint_at(&mut pm.as_mut(), p, (0, 0)));
        let mut painted = 0;
        for pixel in pm.data().chunks_exact(4).filter(|v| v[3] > 0) {
            assert!(pixel[..3].iter().all(|c| *c <= pixel[3]));
            if pixel[3] > 100 {
                if p == 0. {
                    assert!(pixel[2] > pixel[0]);
                }
                if p == 1. {
                    assert!(pixel[0] > pixel[2]);
                }
                painted += 1;
            }
        }
        assert!(painted > 4);
    }
}

#[test]
fn invalid_or_clipped_frames_do_not_partially_paint_or_allocate_large_surfaces() {
    let (a, mut b) = covers(art(12, 12));
    let mut layer = Overlay::default();
    assert!(layer.prepare_offscreen(a.clone(), b.clone()).any());
    let mut pm = Pixmap::new(96, 96).unwrap();
    assert!(!layer.paint_at(&mut pm.as_mut(), f32::NAN, (-100, -60)));
    assert!(!layer.paint_at(&mut pm.as_mut(), 1., (-40, -60)));
    assert!(pm.data().iter().all(|v| *v == 0));
    b.cover.as_mut().unwrap().x = 8000.;
    assert!(!layer.prepare_offscreen(a.clone(), b.clone()).any());
    b.cover.as_mut().unwrap().x = f32::NAN;
    assert!(!layer.prepare_offscreen(a, b).any());
    assert!(!layer.active());
}

#[test]
fn hidden_layer_is_passive_and_releases_its_window_on_failure_or_drop() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let (a, b) = covers(art(16, 16));
    let mut overlay = Overlay::default();
    assert!(overlay.prepare(a.clone(), b.clone()).cover);
    let hwnd = overlay.layer.as_ref().unwrap().handle();
    let styles = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let required = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    assert_eq!(styles & required.0, required.0);
    assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
    assert!(overlay.show(0.5));
    assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
    assert!(!overlay.show(f32::NAN));
    assert!(!overlay.active());
    assert!(!unsafe { IsWindow(hwnd).as_bool() });
    assert!(overlay.prepare(a, b).cover);
    let hwnd = overlay.layer.as_ref().unwrap().handle();
    drop(overlay);
    assert!(!unsafe { IsWindow(hwnd).as_bool() });
}
