//! 退出时继续处理 Windows 消息，让已开始的写入完成。运行中的录制要先关闭编码器，再发布成品。
use super::{
    api::{Activity, Page},
    state, Event,
};
use crate::{i18n::t, menubar::BarEv, App, Ev};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
};
mod prompt;

thread_local! {
    /// 计数属于投递任务的主循环，不在各测试或其它线程之间共用。
    static WRITES:Arc<AtomicUsize>=Arc::default();
}

/// 界面提交写操作时创建，随工作项一起移交到后台。通道断开、任务被合并或写入结束都会释放。
/// 截图与录屏可以从编辑器线程开始，仍由 system 内单独的准入锁防止它们与关机同时开始。
#[must_use]
pub(crate) struct PendingWrite(Arc<AtomicUsize>);

impl PendingWrite {
    pub(crate) fn new() -> Self {
        WRITES.with(|count| {
            count.fetch_add(1, Ordering::AcqRel);
            Self(count.clone())
        })
    }

    pub(crate) fn pending() -> bool {
        WRITES.with(|count| count.load(Ordering::Acquire) != 0)
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub(crate) struct Exit {
    pub restart: bool,
    pub waiting: bool,
    forced: bool,
    started: Option<Instant>,
    slow: bool,
    pressed: bool,
    timer: usize,
    prompt: Option<prompt::Prompt>,
}

impl Exit {
    fn reset(&mut self) {
        if self.timer != 0 {
            unsafe {
                let _ = KillTimer(HWND::default(), self.timer);
            }
        }
        *self = Self::default();
    }

    fn cancel_on(&mut self, event: &Ev, hit: impl Fn(i32) -> bool) -> bool {
        if self.forced {
            return false;
        }
        match event {
            Ev::Island(Event::StayOpen(hwnd)) => {
                return self.prompt.as_ref().is_some_and(|p| p.matches(*hwnd))
            }
            Ev::Bar(BarEv::Down(x,_)) => self.pressed = hit(*x),
            Ev::Bar(BarEv::Leave) => self.pressed = false,
            Ev::Bar(BarEv::Up(x,_)) => return std::mem::take(&mut self.pressed) && hit(*x),
            _ => {}
        }
        false
    }

    /// 短写入不弹窗。菜单栏隐藏、胶囊只够显示图标或写入很慢时，给出可键盘操作的备用入口。
    fn needs_prompt(&self, visible_width: f32, elapsed: Duration) -> bool {
        self.waiting
            && !self.forced
            && self.prompt.is_none()
            && (self.slow || visible_width < 146. && elapsed >= Duration::from_millis(750))
    }
}

unsafe extern "system" fn check_writes(_: HWND, _: u32, _: usize, _: u32) {
    super::send(Event::Wake);
}

impl App {
    fn island_exit_pending(&self) -> bool {
        self.island.system.exit_pending() || PendingWrite::pending()
    }

    fn saving_indicator(&mut self) {
        let label = if self.island.exit.forced {
            t("Finishing file operations…")
        } else if self.island.exit.slow {
            t("Still saving. Click to cancel quitting.")
        } else {
            t("Saving… Click to stay open")
        };
        let status = Activity::new(Page::Home, 100, label, 0);
        let mut model = state::summarize(&self.island.settings, &[status], true);
        model.reduce_motion = true;
        model.width_limit = 400.;
        if let Some(bar) = self.bar.as_mut() {
            bar.set_island(Some(model), false);
        }
    }

    /// 返回 true 才能离开主循环。更新和重启不能在旧进程仍持有录制文件时提前开始。
    pub(crate) fn begin_island_exit(&mut self, forced: bool) -> bool {
        self.cancel_island_transitions();
        self.island.exit.forced |= forced;
        if forced {
            self.island.exit.prompt = None;
        }
        self.island.system.begin_exit();
        if !self.island_exit_pending() {
            return self.finish_island_exit();
        }
        if !self.island.exit.waiting {
            self.island.exit.waiting = true;
            self.island.exit.started = Some(Instant::now());
            self.island.shortcuts.stop();
            self.island.agents.begin_exit();
            self.close_flyout();
            crate::flyout::finish_exit(None);
            self.island.exit.timer = unsafe { SetTimer(HWND::default(), 0, 250, Some(check_writes)) };
        }
        self.saving_indicator();
        false
    }

    fn resume_after_exit(&mut self) {
        self.island.exit.reset();
        self.island.system.cancel_exit();
        let enabled = self.island.enabled();
        self.island.shortcuts.apply(&self.island.settings.values, enabled);
        self.handle_island(Event::Wake);
    }

    fn finish_island_exit(&mut self) -> bool {
        let restart = self.island.exit.restart && !self.island.exit.forced;
        self.island.exit.reset();
        if restart && !crate::restart() {
            self.island.report(t("Could not restart WinDock.").into());
            self.resume_after_exit();
            return false;
        }
        true
    }

    /// 写入期间不再分发启动新任务的命令。用户点击提示可以取消退出，不能取消已经生效的文件操作。
    pub(crate) fn wait_for_island_exit(&mut self, event: &Ev) -> bool {
        if !self.island_exit_pending() {
            return self.finish_island_exit();
        }
        let bar = &self.bar;
        if self
            .island
            .exit
            .cancel_on(event, |x| bar.as_ref().is_some_and(|b| b.island.hit(x)))
        {
            self.resume_after_exit();
            return false;
        }
        let elapsed = self.island.exit.started.map_or(Duration::ZERO, |t| t.elapsed());
        if !self.island.exit.slow && elapsed >= Duration::from_secs(8) {
            self.island.exit.slow = true;
            self.saving_indicator();
        }
        let width = self
            .bar
            .as_ref()
            .filter(|_| !self.bar_away)
            .and_then(|b| b.island.target())
            .map_or(0., |s| s.width);
        if self.island.exit.needs_prompt(width, elapsed) {
            self.island.exit.prompt = prompt::Prompt::open(HWND(self.island.hwnd as _));
            if self.island.exit.prompt.is_none() && width < 146. {
                // 创建失败且没有可见的取消入口时不能把用户留在一个无法操作的程序里。
                self.resume_after_exit();
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disconnected_channel_releases_only_its_own_write() {
        assert!(!PendingWrite::pending());
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(PendingWrite::new()).unwrap();
        let other = PendingWrite::new();
        assert!(PendingWrite::pending());
        drop(rx);
        assert!(PendingWrite::pending());
        std::thread::spawn(move || drop(other)).join().unwrap();
        assert!(!PendingWrite::pending());
        assert!(tx.send(PendingWrite::new()).is_err());
        assert!(!PendingWrite::pending());
    }
    #[test]
    fn only_a_deliberate_click_can_cancel_a_user_exit() {
        let mut exit = Exit::default();
        let hit = |x| (10..80).contains(&x);
        let down = Ev::Bar(BarEv::Down(52,0));
        let up = Ev::Bar(BarEv::Up(52,0));
        assert!(!exit.cancel_on(&up, hit));
        assert!(!exit.cancel_on(&down, hit));
        assert!(!exit.cancel_on(&Ev::Bar(BarEv::Leave), hit));
        assert!(!exit.cancel_on(&up, hit));
        assert!(!exit.cancel_on(&down, hit));
        assert!(exit.cancel_on(&up, hit));
        exit.forced = true;
        assert!(!exit.cancel_on(&down, hit));
        assert!(!exit.cancel_on(&up, hit));
    }

    #[test]
    fn slow_or_hidden_user_exit_keeps_an_accessible_way_back() {
        let mut exit = Exit {
            waiting: true,
            ..Exit::default()
        };
        assert!(!exit.needs_prompt(0., Duration::from_millis(100)));
        assert!(exit.needs_prompt(0., Duration::from_secs(1)));
        assert!(exit.needs_prompt(28., Duration::from_secs(1)));
        assert!(!exit.needs_prompt(224., Duration::from_secs(1)));
        exit.slow = true;
        assert!(exit.needs_prompt(224., Duration::from_secs(9)));
        exit.forced = true;
        assert!(!exit.needs_prompt(0., Duration::from_secs(15)));
    }
}
