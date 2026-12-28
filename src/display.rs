//! Physical monitor coordinates; DIPs are local to each monitor's scale.
use windows::Win32::Foundation::{BOOL, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    pub id: HMONITOR,
    pub rect: RECT,
    pub scale: f64,
    pub primary: bool,
}

impl Display {
    fn read(id: HMONITOR) -> Option<Self> {
        unsafe {
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(id, &mut info).as_bool() { return None; }
            let (mut dx, mut dy) = (96, 96);
            let scale = if GetDpiForMonitor(id, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 { dx as f64 / 96.0 } else { 1.0 };
            Some(Self { id, rect: info.rcMonitor, scale, primary: info.dwFlags & 1 != 0 })
        }
    }

    pub fn primary() -> Self {
        unsafe {
            let id = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            Self::read(id).unwrap_or_else(|| Self { id, primary: true, scale: 1.0, rect: RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) } })
        }
    }

    pub fn dimensions(self) -> (f64, f64, f64) {
        ((self.rect.right - self.rect.left) as f64 / self.scale, (self.rect.bottom - self.rect.top) as f64 / self.scale, self.scale)
    }

    pub fn bottom_strip(self, height: i32) -> RECT { RECT { top: self.rect.bottom - height, ..self.rect } }

    pub fn left_strip(self, width: i32) -> RECT { RECT { right: self.rect.left + width, ..self.rect } }

    pub fn right_strip(self, width: i32) -> RECT { RECT { left: self.rect.right - width, ..self.rect } }

    pub fn at_bottom(self, p: POINT) -> bool {
        let r = self.bottom_strip(2);
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }

    pub fn at_left(self, p: POINT) -> bool {
        let r = self.left_strip(2);
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }

    pub fn at_right(self, p: POINT) -> bool {
        let r = self.right_strip(2);
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }
}

/// Work area and scale of the monitor from which the user opens the Apps window.
pub fn at_point(pt: POINT) -> Display {
    let id = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY) };
    Display::read(id).unwrap_or_else(Display::primary)
}

pub fn cursor_work_area() -> (RECT, f64) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        work_at(pt)
    }
}

pub fn work_at(pt: POINT) -> (RECT, f64) {
    unsafe {
        let display = at_point(pt);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let rect = if GetMonitorInfoW(display.id, &mut info).as_bool() { info.rcWork } else { display.rect };
        (rect, display.scale)
    }
}

pub fn secondary() -> Vec<Display> {
    all().into_iter().filter(|d| !d.primary).collect()
}

/// 在显示拓扑稳定后一次读取所有活动路径。保留分数刷新率，避免 59.94 Hz 被当作 60 Hz 后周期性跳帧。
pub(crate) fn refresh_periods() -> Vec<(isize, Option<std::time::Duration>)> {
    use windows::Win32::Devices::Display::*;
    use windows::Win32::Graphics::Gdi::{DEVMODEW, EnumDisplaySettingsW, ENUM_CURRENT_SETTINGS, MONITORINFOEXW};
    type Device = [u16; 32];
    fn active(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Option<Vec<(Device, std::time::Duration)>> {
        unsafe {
            let (mut count, mut modes) = (0, 0);
            GetDisplayConfigBufferSizes(flags, &mut count, &mut modes).ok().ok()?;
            if count == 0 || modes == 0 { return None; }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
            let mut info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
            QueryDisplayConfig(flags, &mut count, paths.as_mut_ptr(), &mut modes, info.as_mut_ptr(), None).ok().ok()?;
            let mut result = Vec::new();
            for path in paths.iter().take(count as usize) {
                let rate = path.targetInfo.refreshRate;
                let Some(period) = refresh_period(rate.Numerator, rate.Denominator) else { continue };
                let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
                source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
                source.header.size = std::mem::size_of_val(&source) as u32;
                source.header.adapterId = path.sourceInfo.adapterId;
                source.header.id = path.sourceInfo.id;
                if DisplayConfigGetDeviceInfo(&mut source.header) == 0 {
                    result.push((source.viewGdiDeviceName, period));
                }
            }
            Some(result)
        }
    }
    let flags = QDC_ONLY_ACTIVE_PATHS | QDC_VIRTUAL_MODE_AWARE | QDC_VIRTUAL_REFRESH_RATE_AWARE;
    let paths = active(flags).or_else(|| active(QDC_ONLY_ACTIVE_PATHS)).unwrap_or_default();
    all().into_iter().map(|screen| unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of_val(&info) as u32;
        let key = screen.id.0 as isize;
        if !GetMonitorInfoW(screen.id, &mut info.monitorInfo).as_bool() { return (key, None); }
        let period = paths.iter().find(|(name, _)| name == &info.szDevice).map(|(_, t)| *t).or_else(|| {
            // 远程会话和部分虚拟显示驱动没有可用的活动路径。
            let mut mode = DEVMODEW::default();
            mode.dmSize = std::mem::size_of_val(&mode) as u16;
            EnumDisplaySettingsW(windows::core::PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode)
                .as_bool().then(|| refresh_period(mode.dmDisplayFrequency, 1)).flatten()
        });
        (key, period)
    }).collect()
}

fn refresh_period(numerator: u32, denominator: u32) -> Option<std::time::Duration> {
    // GDI 用 0 或 1 表示驱动默认值。异常值不能创建零长度的唤醒周期。
    if denominator == 0 || numerator <= denominator { return None; }
    let seconds = denominator as f64 / numerator as f64;
    (seconds >= 0.000_1).then(|| std::time::Duration::from_secs_f64(seconds))
}

#[test]
fn fractional_and_unspecified_refresh_rates_are_distinct() {
    assert!(refresh_period(60_000, 1001) > refresh_period(60, 1));
    assert_eq!(refresh_period(120, 1).unwrap().as_nanos(), 8_333_333);
    for (n, d) in [(0, 0), (0, 1), (1, 1), (60, 0), (u32::MAX, 1)] {
        assert_eq!(refresh_period(n, d), None);
    }
}

fn all() -> Vec<Display> {
    unsafe extern "system" fn each(id: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        if let Some(d) = Display::read(id) { (*(data.0 as *mut Vec<Display>)).push(d); }
        true.into()
    }
    let mut out = Vec::new();
    unsafe { let _ = EnumDisplayMonitors(HDC::default(), None, Some(each), LPARAM(&mut out as *mut _ as isize)); }
    out
}

/// The monitor the dock belongs on. A bottom dock stays on the primary. A left dock is the one at the
/// left of the desktop, a right dock the one at the right: one dock, as on macOS, not a copy on each screen.
pub fn dock_monitor(edge: crate::config::DockEdge) -> Display {
    home(edge, &all()).unwrap_or_else(Display::primary)
}

/// Which of `monitors` hosts a dock on `edge`. Ties prefer the primary, then the topmost.
pub fn home(edge: crate::config::DockEdge, monitors: &[Display]) -> Option<Display> {
    let pick = match edge {
        crate::config::DockEdge::Bottom => monitors.iter().find(|d| d.primary),
        crate::config::DockEdge::Left => monitors.iter().min_by(|a, b| {
            a.rect.left.cmp(&b.rect.left).then(b.primary.cmp(&a.primary)).then(a.rect.top.cmp(&b.rect.top))
        }),
        crate::config::DockEdge::Right => monitors.iter().max_by(|a, b| {
            a.rect.right.cmp(&b.rect.right).then(a.primary.cmp(&b.primary)).then(b.rect.top.cmp(&a.rect.top))
        }),
    };
    pick.copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secondary_above_left_with_mixed_dpi() {
        let d = Display { id: HMONITOR::default(), primary: false, scale: 1.5, rect: RECT { left: -1920, top: -1080, right: 0, bottom: 0 } };
        assert_eq!(d.dimensions(), (1280.0, 720.0, 1.5));
        assert_eq!(d.bottom_strip(90).top, -90);
        assert_eq!(d.left_strip(40), RECT { left: -1920, top: -1080, right: -1880, bottom: 0 });
        assert_eq!(d.right_strip(40), RECT { left: -40, top: -1080, right: 0, bottom: 0 });
        assert!(d.at_bottom(POINT { x: -1920, y: -2 }));
        assert!(!d.at_bottom(POINT { x: 0, y: -1 }));
        assert!(!d.at_bottom(POINT { x: -1, y: 0 }));
        assert!(d.at_left(POINT { x: -1919, y: -500 }));
        assert!(!d.at_left(POINT { x: -1800, y: -500 }));
        assert!(d.at_right(POINT { x: -1, y: -500 }));
        assert!(!d.at_right(POINT { x: -100, y: -500 }));
    }

    fn mon(primary: bool, left: i32, top: i32, right: i32, bottom: i32) -> Display {
        Display { id: HMONITOR::default(), primary, scale: 1.0, rect: RECT { left, top, right, bottom } }
    }

    #[test]
    fn a_side_dock_sits_on_the_outer_monitor_and_the_bottom_one_stays_on_the_primary() {
        use crate::config::DockEdge;
        // primary in the middle, a screen to its left and one to its right
        let screens = [mon(false, -1920, 0, 0, 1080), mon(true, 0, 0, 1920, 1080), mon(false, 1920, 0, 3840, 1080)];
        assert_eq!(super::home(DockEdge::Bottom, &screens).unwrap().rect.left, 0);
        assert_eq!(super::home(DockEdge::Left, &screens).unwrap().rect.left, -1920);
        assert_eq!(super::home(DockEdge::Right, &screens).unwrap().rect.right, 3840);
        // two monitors share the left edge: the primary wins, else the top one
        let stacked = [mon(false, 0, 1080, 1920, 2160), mon(true, 0, 0, 1920, 1080)];
        assert!(super::home(DockEdge::Left, &stacked).unwrap().primary);
        let both_side = [mon(false, 0, 1080, 1920, 2160), mon(false, 0, 0, 1920, 1080)];
        assert_eq!(super::home(DockEdge::Left, &both_side).unwrap().rect.top, 0);
        assert!(super::home(DockEdge::Bottom, &[]).is_none());
    }
}
