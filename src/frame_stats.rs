//! 可选的操作耗时诊断。只记录阶段名称、轮次与单调时钟间隔，不记录窗口标题、内容或按键值。
//! MACDOCK_FRAME_STATS=1 在启动时启用，绘制线程绝不等待磁盘。

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Recorder {
    epoch: Instant,
    samples: mpsc::SyncSender<Sample>,
}

struct Sample {
    phase: &'static str,
    session: usize,
    micros: usize,
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();
static FOREGROUND: Mutex<Option<PendingFocus>> = Mutex::new(None);
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
static MISSED: AtomicBool = AtomicBool::new(false);
const MISSED_LINE: &str = "0 frame_stats_dropped 0us\n";
const TRUNCATED_LINE: &str = "0 frame_stats_truncated 0us\n";

struct PendingFocus {
    target: isize,
    session: usize,
    released: usize,
    requested: usize,
}

impl PendingFocus {
    fn elapsed(&self, hwnd: isize, observed: usize) -> Option<usize> {
        if self.target != hwnd || observed < self.requested {
            return None;
        }
        observed.checked_sub(self.released)
    }
}

pub fn init() {
    if !std::env::var_os("MACDOCK_FRAME_STATS").is_some_and(|v| v == "1") {
        return;
    }
    let (samples, events) = mpsc::sync_channel(512);
    if std::thread::Builder::new()
        .name("frame-stats".into())
        .spawn(move || write_samples(events))
        .is_ok()
    {
        let _ = RECORDER.set(Recorder {
            epoch: Instant::now(),
            samples,
        });
    }
}

/// 无采样时返回 0，钩子不读环境变量、不分配、不访问文件。
pub fn now_us() -> usize {
    RECORDER
        .get()
        .map_or(0, |r| r.epoch.elapsed().as_micros() as usize + 1)
}

pub fn since(phase: &'static str, session: usize, start: usize) {
    if start != 0 {
        record(phase, session, now_us().saturating_sub(start));
    }
}

pub(crate) fn record(phase: &'static str, session: usize, micros: usize) {
    if let Some(r) = RECORDER.get() {
        if let Err(mpsc::TrySendError::Full(_)) = r.samples.try_send(Sample {
            phase,
            session,
            micros,
        }) {
            MISSED.store(true, Ordering::Relaxed);
        }
    }
}

/// 记录应用进入前台的事件。该事件与输入框实际处理按键分别验收。
pub fn expect_foreground(target: isize, session: usize, released: usize) {
    if RECORDER.get().is_none() {
        return;
    }
    if let Ok(mut pending) = FOREGROUND.lock() {
        *pending = (released != 0).then_some(PendingFocus {
            target,
            session,
            released,
            requested: now_us(),
        });
    }
}

pub fn foreground(hwnd: isize, observed: usize) {
    if observed == 0 {
        return;
    }
    let Ok(mut pending) = FOREGROUND.lock() else {
        return;
    };
    let Some(event) = pending.as_ref() else {
        return;
    };
    if observed.saturating_sub(event.released) > 2_000_000 {
        *pending = None;
    } else if let Some(elapsed) = event.elapsed(hwnd, observed) {
        record("release_to_foreground_event", event.session, elapsed);
        since("foreground_queue", event.session, observed);
        *pending = None;
    }
}

/// 活跃期间采样，相邻两轮之间的静置时间不计为长帧。
#[derive(Default)]
pub struct FrameClock {
    previous: usize,
}

impl FrameClock {
    pub fn tick(&mut self, phase: &'static str, session: usize) {
        if let Some(gap) = self.gap(now_us()) {
            record(phase, session, gap);
        }
    }

    fn gap(&mut self, now: usize) -> Option<usize> {
        let previous = std::mem::replace(&mut self.previous, now);
        if previous == 0 {
            return None;
        }
        now.checked_sub(previous)
    }

    pub fn idle(&mut self) {
        self.previous = 0;
    }
}

fn write_samples(events: mpsc::Receiver<Sample>) {
    let path = std::path::PathBuf::from(crate::config::dir()).join("frame-stats.log");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let Ok(info) = file.metadata() else { return };
    write_batches(
        &mut file,
        events,
        MAX_LOG_BYTES.saturating_sub(info.len()),
        &MISSED,
    );
}

fn write_batches(
    out: &mut impl Write,
    events: mpsc::Receiver<Sample>,
    mut remaining: u64,
    missed: &AtomicBool,
) {
    let mut batch = String::with_capacity(8192);
    // 预留一行指明采样不完整，离线报告不得把截断的一段当作完整验收。
    let reserve = if remaining >= TRUNCATED_LINE.len() as u64 {
        TRUNCATED_LINE
    } else {
        ""
    };
    while remaining > 0 {
        let Ok(mut sample) = events.recv() else { break };
        batch.clear();
        // 仅后台线程批量写入，停止操作时不再定时唤醒。
        for i in 1..=128 {
            use std::fmt::Write as _;
            let before = batch.len();
            let _ = writeln!(
                batch,
                "{} {} {}us",
                sample.session, sample.phase, sample.micros
            );
            if (batch.len() + reserve.len()) as u64 > remaining {
                // 到达文件上限时只保留完整记录，不截断也不删除已有日志。
                batch.truncate(before);
                batch.push_str(reserve);
                let _ = out.write_all(batch.as_bytes());
                return;
            }
            if i == 128 || batch.len() >= 8000 {
                break;
            }
            match events.recv_timeout(Duration::from_millis(120)) {
                Ok(next) => sample = next,
                Err(_) => break,
            }
        }
        if missed.swap(false, Ordering::Relaxed) {
            if (batch.len() + MISSED_LINE.len() + reserve.len()) as u64 > remaining {
                batch.push_str(reserve);
                let _ = out.write_all(batch.as_bytes());
                return;
            }
            batch.push_str(MISSED_LINE);
        }
        if out.write_all(batch.as_bytes()).is_err() {
            break;
        }
        remaining -= batch.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(count: usize, limit: u64) -> String {
        let (tx, rx) = mpsc::channel();
        for session in 0..count {
            tx.send(Sample {
                session,
                phase: "draw",
                micros: 123,
            })
            .unwrap();
        }
        drop(tx);
        let mut result = Vec::new();
        write_batches(&mut result, rx, limit, &AtomicBool::new(false));
        String::from_utf8(result).unwrap()
    }

    #[test]
    fn batches_preserve_order_and_never_write_partial_samples() {
        let data = collect(260, MAX_LOG_BYTES);
        assert_eq!(data.lines().count(), 260);
        for (session, line) in data.lines().enumerate() {
            assert_eq!(line, format!("{session} draw 123us"));
        }
        let first = "0 draw 123us\n";
        assert_eq!(collect(3, first.len() as u64 + 4), first);
        assert_eq!(collect(3, 0), "");
    }

    #[test]
    fn incomplete_samples_are_marked_without_exceeding_the_limit() {
        let first = "0 draw 123us\n";
        let cap = (first.len() + TRUNCATED_LINE.len()) as u64;
        assert_eq!(collect(2, cap), format!("{first}{TRUNCATED_LINE}"));
        let (tx, rx) = mpsc::channel();
        tx.send(Sample {
            session: 0,
            phase: "draw",
            micros: 123,
        })
        .unwrap();
        drop(tx);
        let mut out = Vec::new();
        write_batches(&mut out, rx, MAX_LOG_BYTES, &AtomicBool::new(true));
        assert_eq!(out, format!("{first}{MISSED_LINE}").as_bytes());
    }

    #[test]
    fn idle_time_does_not_extend_the_next_frame_interval() {
        let mut clock = FrameClock::default();
        assert_eq!(clock.gap(1_000), None);
        assert_eq!(clock.gap(9_333), Some(8_333));
        clock.idle();
        assert_eq!(clock.gap(10_000_000), None);
        assert_eq!(clock.gap(10_016_666), Some(16_666));
    }

    #[test]
    fn stale_foreground_events_cannot_finish_a_new_measurement() {
        let focus = PendingFocus {
            target: 9,
            released: 250,
            requested: 300,
            session: 1,
        };
        assert_eq!(focus.elapsed(9, 298), None);
        assert_eq!(focus.elapsed(8, 312), None);
        assert_eq!(focus.elapsed(9, 400), Some(150));
    }
}
