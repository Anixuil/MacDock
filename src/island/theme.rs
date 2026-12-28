//! 宿主在启动、主题或辅助功能设置变化时更新系统配色。动画和绘制期间不访问注册表。
use std::cell::Cell;
use windows::Win32::{
    Graphics::Gdi::{
        GetSysColor, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, SYS_COLOR_INDEX,
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::*,
    },
};

pub type Rgba = (u8, u8, u8, u8);

/// 数字是已发布配置与备份中的稳定标识。前三项必须保持旧顺序。
pub(super) const MATERIAL_LABELS: [&str; 4] = ["Classic", "Frosted", "Liquid Glass", "Follow WinDock"];
pub(super) const FOLLOW_WINDOCK: u64 = 3;

/// 未指定材质的配置跟随主程序，不在读取时写回某个具体的玻璃效果。
pub(super) fn material_choice(v: &serde_json::Value) -> u64 {
    v["panel_material"]
        .as_u64()
        .filter(|id| *id <= FOLLOW_WINDOCK)
        .unwrap_or(FOLLOW_WINDOCK)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Material {
    Classic,
    Frosted,
    Liquid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PanelStyle {
    pub material: Material,
    pub fill: Rgba,
    pub light: bool,
}

impl PanelStyle {
    pub fn read(v: &serde_json::Value) -> Self {
        let theme = Palette::from_options(v);
        let material = if theme.contrast {
            Material::Classic
        } else {
            match material_choice(v) {
                0 => Material::Classic,
                1 => Material::Frosted,
                2 => Material::Liquid,
                // 未指定材质时跟随 WinDock 控制中心，明确保存的经典和磨砂偏好保留。
                _ => Material::Liquid,
            }
        };
        Self {
            material,
            fill: theme.background,
            light: theme.light,
        }
    }
    pub fn uses_backdrop(self) -> bool {
        self.material != Material::Classic
    }
}

/// 已保存的配置可能没有独立的半透明选项，顶栏和面板在这种情况下使用同一材质偏好。
pub(crate) fn translucent(v: &serde_json::Value) -> bool {
    v["glass"].as_bool().unwrap_or_else(|| material_choice(v) != 0)
}

pub(crate) fn high_contrast() -> bool {
    SYSTEM.get().contrast.is_some()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct SystemColors {
    light: bool,
    contrast: Option<(Rgba, Rgba, Rgba, Rgba)>,
}

thread_local! {static SYSTEM:Cell<SystemColors>=Cell::new(SystemColors::default());}

fn system_color(index: SYS_COLOR_INDEX) -> Rgba {
    let raw = unsafe { GetSysColor(index) };
    (raw as u8, (raw >> 8) as u8, (raw >> 16) as u8, 255)
}

pub fn refresh() {
    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some(&mut contrast as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    let override_colors = (ok && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)).then(|| {
        (
            system_color(COLOR_WINDOW),
            system_color(COLOR_WINDOWTEXT),
            system_color(COLOR_HIGHLIGHT),
            system_color(COLOR_HIGHLIGHTTEXT),
        )
    });
    SYSTEM.set(SystemColors {
        light: !crate::sysctl::dark(),
        contrast: override_colors,
    });
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub background: Rgba,
    pub foreground: Rgba,
    pub secondary: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub highlight: Rgba,
    pub light: bool,
    pub contrast: bool,
}

impl Palette {
    pub fn from_options(v: &serde_json::Value) -> Self {
        let system = SYSTEM.get();
        if let Some((background, foreground, accent, on_accent)) = system.contrast {
            return Self {
                background,
                foreground,
                secondary: foreground,
                accent,
                on_accent,
                highlight: foreground,
                light: background.1 > foreground.1,
                contrast: true,
            };
        }
        let light = match v["look"].as_str() {
            Some("dark") => false,
            Some("light") => true,
            _ => system.light,
        };
        if light {
            Self {
                // “半透明胶囊”只覆盖顶栏。面板由自身材质提供玻璃，纯色回退始终保持可读性。
                background: (246, 248, 252, 253),
                foreground: (20, 29, 47, 255),
                secondary: (71, 83, 104, 255),
                accent: (12, 94, 200, 255),
                on_accent: (255, 255, 255, 255),
                highlight: (11, 83, 169, 255),
                light: true,
                contrast: false,
            }
        } else {
            Self {
                background: (24, 26, 31, 251),
                foreground: (244, 246, 251, 255),
                secondary: (185, 193, 207, 255),
                accent: (16, 109, 221, 255),
                on_accent: (255, 255, 255, 255),
                highlight: (133, 193, 255, 255),
                light: false,
                contrast: false,
            }
        }
    }

    pub fn shade(self, alpha: u8) -> Rgba {
        if self.contrast {
            (
                self.foreground.0,
                self.foreground.1,
                self.foreground.2,
                alpha.min(20),
            )
        } else if self.light {
            (23, 42, 80, alpha)
        } else {
            (255, 255, 255, alpha)
        }
    }

    pub fn icon(self, page: super::api::Page) -> Rgba {
        if self.contrast {
            return self.foreground;
        }
        let (r, g, b, a) = page.color();
        if self.light {
            let level = (r as u32 * 3 + g as u32 * 6 + b as u32) / 10;
            let channel = |c: u8| {
                ((c as i32 - 64).max(0) as u32 * 98 / level.saturating_sub(64).max(80)).min(190) as u8
            };
            (channel(r), channel(g), channel(b), a)
        } else {
            (r, g, b, a)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn high_contrast_overrides_all_backdrop_materials() {
        let old = SYSTEM.get();
        let window = (0, 0, 0, 255);
        let text = (255, 255, 255, 255);
        SYSTEM.set(SystemColors {
            light: false,
            contrast: Some((window, text, (0, 128, 99, 255), text)),
        });
        assert!(high_contrast());
        for n in 0..=FOLLOW_WINDOCK {
            let opts = json!({"panel_material":n,"look":"light"});
            let palette = Palette::from_options(&opts);
            assert_eq!(palette.background, window);
            assert_eq!(palette.secondary, text);
            assert!(!PanelStyle::read(&opts).uses_backdrop());
        }
        SYSTEM.set(old);
    }

    #[test]
    fn old_configs_follow_the_system_without_overriding_explicit_materials() {
        let old = SYSTEM.get();
        for light in [false, true] {
            SYSTEM.set(SystemColors {
                light,
                contrast: None,
            });
            assert!(!high_contrast());
            for opts in [
                json!({}),
                json!({"look":"auto","panel_material":3}),
                json!({"panel_material":99}),
            ] {
                let panel = PanelStyle::read(&opts);
                assert_eq!(material_choice(&opts), FOLLOW_WINDOCK);
                assert!(panel.material == Material::Liquid);
                assert_eq!(panel.light, light);
                assert!(translucent(&opts));
            }
            assert!(PanelStyle::read(&json!({"look":"light"})).light);
            assert!(!PanelStyle::read(&json!({"look":"dark"})).light);
            for (id, kind) in [
                (0, Material::Classic),
                (1, Material::Frosted),
                (2, Material::Liquid),
                (3, Material::Liquid),
            ] {
                let mut v = json!({"panel_material":id});
                let panel = PanelStyle::read(&v);
                assert!(panel.material == kind);
                assert_eq!(translucent(&v), id != 0);
                for enabled in [false, true] {
                    v["glass"] = json!(enabled);
                    assert_eq!(translucent(&v), enabled);
                    assert!(PanelStyle::read(&v) == panel);
                }
            }
        }
        SYSTEM.set(old);
    }
}
