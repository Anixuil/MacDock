//! Selection helpers operate on the frozen image. Window snap records geometry
//! only; it never captures covered content or asks an application for text.
use super::{
    image::{Area, Point},
    ui,
};
use tiny_skia::Pixmap;
use windows::Win32::{
    Foundation::{BOOL, HWND, LPARAM, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::HDC,
    },
    UI::WindowsAndMessaging::*,
};

fn clip(screen: Area, window: RECT) -> Option<Area> {
    let left = window.left.max(screen.x);
    let right = window.right.min(screen.x + screen.w as i32);
    let top = window.top.max(screen.y);
    let bottom = window.bottom.min(screen.y + screen.h as i32);
    if right - left < 8 || bottom - top < 8 {
        return None;
    }
    Some(Area {
        x: left - screen.x,
        y: top - screen.y,
        w: (right - left) as u32,
        h: (bottom - top) as u32,
    })
}

pub(super) fn windows(screen: Area) -> Vec<Area> {
    struct List {
        screen: Area,
        areas: Vec<Area>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut List);
        if list.areas.len() >= 256 {
            return BOOL(0);
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || hwnd == GetShellWindow() {
            return BOOL(1);
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0
            || pid == std::process::id()
            || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0
        {
            return BOOL(1);
        }
        let mut hidden = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut hidden as *mut u32).cast(), 4);
        if hidden != 0 {
            return BOOL(1);
        }
        let mut affinity = 0;
        if GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok() && affinity != 0 {
            return BOOL(1);
        }
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(hwnd, &mut rect).is_err()
        {
            return BOOL(1);
        }
        if let Some(area) = clip(list.screen, rect) {
            list.areas.push(area);
        }
        BOOL(1)
    }
    let mut list = List {
        screen,
        areas: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&mut list as *mut List) as isize));
    }
    list.areas
}

pub(super) fn snap(areas: &[Area], cursor: Point) -> Option<Area> {
    areas.iter().copied().find(|a| {
        cursor.x >= a.x && cursor.y >= a.y && cursor.x < a.x + a.w as i32 && cursor.y < a.y + a.h as i32
    })
}

fn magnifier_origin(point: Point, viewport: Area, size: i32, gap: i32) -> Point {
    let axis = |p: i32, base: i32, extent: u32| {
        let edge = base + extent as i32 - size;
        if p + gap <= edge {
            p + gap
        } else {
            (p - gap - size).clamp(base, edge.max(base))
        }
    };
    Point {
        x: axis(point.x, viewport.x, viewport.w),
        y: axis(point.y, viewport.y, viewport.h),
    }
}

pub(super) fn magnifier(dc: HDC, image: &Pixmap, cursor: Point, screen: Area, dpi: f32) {
    let cursor = cursor.clamp(image.width(), image.height());
    let cell = ui::scaled(dpi, 8).max(4);
    const Z: i32 = 7;
    let box_w = cell * (Z * 2 + 1);
    let band = ui::scaled(dpi, 25);
    let pad = ui::scaled(dpi, 3);
    let dot = Point {
        x: cursor.x + screen.x,
        y: cursor.y + screen.y,
    };
    let mut work = ui::monitor(dot).0;
    work.x -= screen.x;
    work.y -= screen.y;
    let side = box_w + 2 * pad;
    let base = magnifier_origin(cursor, work, side + band, ui::scaled(dpi, 22));
    let label = Area {
        x: base.x,
        y: base.y + side,
        w: side as u32,
        h: band as u32,
    };
    ui::fill(
        dc,
        Area {
            x: base.x,
            y: base.y,
            w: side as u32,
            h: (side + band) as u32,
        },
        ui::BACK,
    );
    let mut code = String::new();
    for dy in -Z..=Z {
        for dx in -Z..=Z {
            let sample = Point {
                x: cursor.x + dx,
                y: cursor.y + dy,
            }
            .clamp(image.width(), image.height());
            let offset = 4 * (sample.y as usize * image.width() as usize + sample.x as usize);
            let p = &image.data()[offset..offset + 3];
            let x = base.x + pad + (dx + Z) * cell;
            let y = base.y + pad + (dy + Z) * cell;
            let pixel = Area {
                x,
                y,
                w: cell as u32,
                h: cell as u32,
            };
            if dx == 0 && dy == 0 {
                ui::fill(dc, pixel, ui::BLUE);
                ui::fill(
                    dc,
                    Area {
                        x: x + 1,
                        y: y + 1,
                        w: (cell - 2) as u32,
                        h: (cell - 2) as u32,
                    },
                    ui::rgb(p[2], p[1], p[0]),
                );
                code = format!("#{:02X}{:02X}{:02X}", p[2], p[1], p[0]);
            } else {
                ui::fill(dc, pixel, ui::rgb(p[2], p[1], p[0]));
            }
        }
    }
    ui::text(dc, label, &code, ui::WHITE, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipped_window_on_negative_monitor_wins_in_z_order() {
        let desktop = Area {
            x: -1600,
            y: -300,
            w: 3520,
            h: 1380,
        };
        let front = clip(
            desktop,
            RECT {
                left: -2010,
                top: -400,
                right: -200,
                bottom: 500,
            },
        )
        .unwrap();
        assert_eq!(
            front,
            Area {
                x: 0,
                y: 0,
                w: 1400,
                h: 800
            }
        );
        let behind = Area {
            x: 0,
            y: 0,
            w: desktop.w,
            h: desktop.h,
        };
        assert_eq!(snap(&[front, behind], Point { x: 50, y: 70 }), Some(front));
        assert_eq!(snap(&[front, behind], Point { x: 1400, y: 70 }), Some(behind));
        assert!(clip(
            desktop,
            RECT {
                left: 1919,
                right: 1980,
                top: 0,
                bottom: 60
            }
        )
        .is_none());
    }
    #[test]
    fn magnifier_changes_side_at_monitor_edges() {
        let viewport = Area {
            x: 500,
            y: 100,
            w: 1200,
            h: 900,
        };
        for p in [
            Point { x: 500, y: 100 },
            Point { x: 1699, y: 999 },
            Point { x: 1030, y: 600 },
        ] {
            let m = magnifier_origin(p, viewport, 170, 24);
            assert!(m.x >= 500 && m.y >= 100 && m.x + 170 <= 1700 && m.y + 170 <= 1000);
            assert!(p.x < m.x || p.x >= m.x + 170);
        }
    }
}
