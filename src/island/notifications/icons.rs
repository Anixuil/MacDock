//! 图标只属于当前 Windows 通知订阅。主循环只读取已完成的图像，Shell 查询由监听线程完成。
use super::inbox::{Notice, Policy};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

const CAPACITY: usize = 64;
const ICON_PX: u32 = 48;
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// 只把系统 AppInfo 返回的单个应用标识交给 AppsFolder，不解析路径、协议或通知中的图像。
fn local_id(id: &str) -> bool {
    id.len() <= 512
        && id.chars().any(char::is_alphanumeric)
        && id
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-' | '!' | '+' | ' ' | '{' | '}'))
}

struct Entry {
    id: String,
    image: Option<Arc<Pixmap>>,
    retry_after: Instant,
}

#[derive(Default)]
pub(super) struct SourceIcons {
    entries: Mutex<VecDeque<Entry>>,
}

impl SourceIcons {
    /// 即使后台正在更新缓存也不等待。本次继续用备用图标，更新完成后会唤醒主循环。
    pub(super) fn get(&self, id: &str) -> Option<Arc<Pixmap>> {
        let entries = self.entries.try_lock().ok()?;
        entries.iter().find(|entry| entry.id == id)?.image.clone()
    }

    /// 同一来源反复推送时复用已解析的图标。失败后只在冷却期结束且收到新消息时重试。
    fn cached(&self, id: &str, now: Instant) -> bool {
        self.entries.lock().is_ok_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.id == id && (entry.image.is_some() || now < entry.retry_after))
        })
    }

    fn save(&self, id: String, image: Option<Pixmap>, now: Instant) -> bool {
        let image = image
            .filter(|pm| pm.width() <= ICON_PX && pm.height() <= ICON_PX)
            .filter(|pm| pm.pixels().iter().any(|p| p.alpha() != 0))
            .map(Arc::new);
        let ready = image.is_some();
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        entries.retain(|entry| entry.id != id);
        if entries.len() >= CAPACITY {
            entries.pop_front();
        }
        entries.push_back(Entry {
            id,
            image,
            retry_after: now + RETRY_AFTER,
        });
        ready
    }
}

/// 只保留有新消息的来源标识。优先处理最新来源，同一应用只排队一次。
#[derive(Default)]
pub(super) struct IconQueue(VecDeque<String>);

impl IconQueue {
    pub(super) fn enqueue(&mut self, notices: &[Notice], policy: &Policy) {
        for item in notices {
            let app = &item.app;
            if item.stamp.is_none()
                || !item.visible_unread()
                || !policy.accepts(app)
                || policy.filters(item)
                || !local_id(&app.id)
            {
                continue;
            }
            self.0.retain(|id| id != &app.id);
            if self.0.len() == CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back(app.id.clone());
        }
    }

    pub(super) fn pending(&self) -> bool {
        !self.0.is_empty()
    }

    /// 消息批次先交给主循环。每轮至多解析一个图标，随后优先检查撤权、退出或新的系统通知。
    pub(super) fn resolve_one(&mut self, icons: &SourceIcons, allowed: impl Fn() -> bool) -> bool {
        self.resolve_with(icons, allowed, crate::shell::icon)
    }

    fn resolve_with(
        &mut self,
        icons: &SourceIcons,
        allowed: impl Fn() -> bool,
        load: impl FnOnce(&str, u32) -> Option<Pixmap>,
    ) -> bool {
        let Some(id) = self.0.pop_back() else { return false };
        if icons.cached(&id, Instant::now()) || !allowed() {
            return false;
        }
        let image = load(&format!(r"shell:AppsFolder\{id}"), ICON_PX);
        allowed() && icons.save(id, image, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::super::inbox::{App, Client, Stamp};
    use super::*;

    fn toast(id: &str, title: &str) -> Notice {
        Notice::from_toast(
            App::from_id(id, "Sample").unwrap(),
            Stamp { id: 1, created: 1 },
            &[title.into()],
        )
    }

    #[test]
    fn a_cancelled_lookup_cannot_publish_pixels_or_block_a_later_retry() {
        let icons = SourceIcons::default();
        let mut queue = IconQueue::default();
        let policy = Policy {
            other: true,
            ..Default::default()
        };
        let notices = [toast("example.app", "Synthetic title")];
        let active = std::cell::Cell::new(false);
        let load = |path: &str, px| {
            assert_eq!(path, r"shell:AppsFolder\example.app");
            let mut pixels = Pixmap::new(px, px).unwrap();
            pixels.fill(tiny_skia::Color::WHITE);
            Some(pixels)
        };
        queue.enqueue(&notices, &policy);
        assert!(!queue.resolve_with(&icons, || active.get(), |_, _| panic!("cancelled")));
        active.set(true);
        queue.enqueue(&notices, &policy);
        assert!(!queue.resolve_with(
            &icons,
            || active.get(),
            |path, px| {
                active.set(false);
                load(path, px)
            }
        ));
        assert!(!icons.cached("example.app", Instant::now()));
        queue.enqueue(&notices, &policy);
        assert!(queue.resolve_with(&icons, || true, load));
        queue.enqueue(&notices, &policy);
        assert!(!queue.resolve_with(&icons, || true, |_, _| panic!("already cached")));
        assert!(icons.get("example.app").is_some());
        let _updating = icons.entries.lock().unwrap();
        assert!(icons.get("example.app").is_none());
    }

    #[test]
    fn icon_queue_only_accepts_allowed_unfiltered_local_app_ids() {
        let mut policy = Policy {
            other: true,
            messages: true,
            ..Default::default()
        };
        policy.rules.entry("blocked".into()).or_default().receive = Some(false);
        policy
            .rules
            .entry("muted".into())
            .or_default()
            .mute
            .push("mute".into());
        let mut queue = IconQueue::default();
        queue.enqueue(
            &[
                Notice::from_flash(Client::WeChat, 51, 5, 10),
                toast("blocked", "Hi"),
                toast("muted", "Mute this"),
                toast("https://example.test", "URL"),
                toast(r"\\host\app", "UNC"),
                toast(r"..\private", "Relative path"),
                toast(r"C:\app.exe", "Path"),
                toast("sample.app", "One"),
                toast("Sample.Client_123!Main", "Two"),
                toast("sample.app", "Three"),
            ],
            &policy,
        );
        assert_eq!(queue.0.pop_back().as_deref(), Some("sample.app"));
        assert_eq!(queue.0.pop_back().as_deref(), Some("Sample.Client_123!Main"));
        assert!(!queue.pending());
    }

    #[test]
    fn icons_share_pixels_reject_blank_images_and_bound_failed_lookups() {
        let icons = SourceIcons::default();
        let now = Instant::now();
        let mut pixels = Pixmap::new(ICON_PX, ICON_PX).unwrap();
        assert!(!icons.save("app".into(), Some(pixels.clone()), now));
        assert!(icons.get("app").is_none());
        assert!(icons.cached("app", now));
        assert!(!icons.cached("app", now + RETRY_AFTER));
        pixels.fill(tiny_skia::Color::WHITE);
        assert!(icons.save("app".into(), Some(pixels), now));
        assert!(Arc::ptr_eq(
            &icons.get("app").unwrap(),
            &icons.get("app").unwrap()
        ));
        assert!(icons.cached("app", now + RETRY_AFTER));
        let mut queue = IconQueue::default();
        let policy = Policy {
            other: true,
            ..Default::default()
        };
        for i in 0..=CAPACITY {
            let id = format!("app.{i}");
            queue.enqueue(&[toast(&id, "Sample")], &policy);
            icons.save(id, None, now);
        }
        assert_eq!(queue.0.len(), CAPACITY);
        assert_eq!(icons.entries.lock().unwrap().len(), CAPACITY);
        assert!(!icons.cached("app.0", now));
        assert!(icons.get("app").is_none());
    }
}
