//! Only take over a readable default DWM border. The application's own colour always wins.
use windows::Win32::Graphics::Dwm::DWMWA_COLOR_DEFAULT;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Border {
    #[default]
    Off,
    Showing(u32),
    Hidden,
    Custom,
    Unavailable,
    Retry(u32),
}

impl Border {
    pub fn note(self) -> Option<&'static str> {
        Some(match self {
            Self::Off | Self::Showing(_) => return None,
            Self::Hidden => "Border hidden while minimized, maximized or full screen.",
            Self::Custom => "This app controls its own border. Its settings are unchanged.",
            Self::Unavailable => "Windows does not expose an editable border for this window.",
            Self::Retry(_) => "Could not restore the border. WinDock will retry.",
        })
    }

    pub fn painted(self) -> Option<u32> {
        match self {
            Self::Showing(value) | Self::Retry(value) => Some(value),
            _ => None,
        }
    }

    /// On suspension or removal, clear only the colour that we actually wrote.
    /// If the application changes its preference mid-pin, yield until the next explicit toggle.
    pub fn sync(
        &mut self,
        tint: Option<u32>,
        visible: bool,
        read: impl FnOnce() -> Option<u32>,
        write: impl FnOnce(u32) -> bool,
    ) {
        let previous = self.painted();
        let wanted = tint.filter(|_| visible);
        let idle = if tint.is_some() { Self::Hidden } else { Self::Off };
        if previous.is_none() {
            if tint.is_some() && matches!(self, Self::Custom | Self::Unavailable) {
                return;
            }
            if wanted.is_none() {
                *self = idle;
                return;
            }
        }
        let Some(actual) = read() else {
            *self = previous.map_or(Self::Unavailable, Self::Retry);
            return;
        };
        if actual != previous.unwrap_or(DWMWA_COLOR_DEFAULT) {
            *self = if tint.is_some() { Self::Custom } else { Self::Off };
            return;
        }
        if previous == wanted || write(wanted.unwrap_or(DWMWA_COLOR_DEFAULT)) {
            *self = wanted.map_or(idle, Self::Showing);
        } else {
            *self = previous.map_or(Self::Unavailable, Self::Retry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dwm::DWMWA_COLOR_NONE;

    #[test]
    fn never_replaces_custom_disabled_or_unreadable_borders() {
        for color in [Some(0x123456), Some(DWMWA_COLOR_NONE), None] {
            let mut border = Border::Off;
            border.sync(Some(0x123456), true, || color, |_| panic!("foreign preference"));
            assert!(border.note().is_some());
            assert!(border.painted().is_none());
            border.sync(None, true, || panic!("nothing owned"), |_| panic!("no restore"));
            assert_eq!(border, Border::Off);
        }
    }

    #[test]
    fn hiding_and_releasing_only_restore_our_own_border() {
        let mut border = Border::Off;
        let mut writes = Vec::new();
        for (visible, actual) in [
            (true, DWMWA_COLOR_DEFAULT),
            (false, 0xaabbcc),
            (true, DWMWA_COLOR_DEFAULT),
        ] {
            border.sync(
                Some(0xaabbcc),
                visible,
                || Some(actual),
                |c| {
                    writes.push(c);
                    true
                },
            );
        }
        assert_eq!(writes, [0xaabbcc, DWMWA_COLOR_DEFAULT, 0xaabbcc]);
        border.sync(
            None,
            false,
            || Some(0x778899),
            |_| panic!("application changed its colour"),
        );
        assert_eq!(border, Border::Off);
    }

    #[test]
    fn temporary_failures_keep_the_original_restoration_claim() {
        let mut border = Border::Showing(0x123456);
        border.sync(None, false, || None, |_| panic!("unreadable"));
        assert_eq!(border, Border::Retry(0x123456));
        border.sync(None, false, || Some(0x123456), |_| false);
        assert_eq!(border, Border::Retry(0x123456));
        border.sync(None, false, || Some(0x123456), |c| c == DWMWA_COLOR_DEFAULT);
        assert_eq!(border, Border::Off);
    }
}
