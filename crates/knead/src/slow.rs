use std::collections::VecDeque;
use std::time::{Duration, Instant};

use knead_ipc::SlowFrame;
use knead_render::timing::DrawTiming;
use tracing::warn;

const SLOW: Duration = Duration::from_millis(20);
const KEPT: usize = 10;
const SPINNING: u64 = 20_000;

/// Turn this on to record slow frames and a flood of event-loop wakeups.
pub const TIMING_ENV: &str = "KNEAD_FRAME_TIMING";

/// What the event loop was woken by.
#[derive(Debug, Clone, Copy)]
#[repr(usize)]
pub enum Why {
    Apps,
    Input,
    Screen,
    Timer,
    Control,
    Window,
    X11,
    Agents,
    Scripts,
    Sandbox,
    Turn,
    Sleep,
    Wallpaper,
    Files,
    Device,
    Session,
}

const WHYS: [&str; 16] = [
    "apps",
    "input",
    "screen",
    "timers",
    "control socket",
    "window",
    "x11",
    "agents",
    "scripts",
    "sandbox",
    "turn",
    "sleep",
    "wallpaper",
    "files",
    "devices",
    "session",
];

/// What the kernel knows of this thread.
#[derive(Debug, Clone, Copy, Default)]
struct Used {
    cpu: Duration,
    /// Times it had to make room for another program.
    pushed: i64,
    /// Times it waited on something to load.
    loads: i64,
}

fn used() -> Used {
    // SAFETY: both only fill in the zeroed struct they are given.
    let (usage, time) = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        let mut time: libc::timespec = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_THREAD, &raw mut usage);
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time);
        (usage, time)
    };
    Used {
        cpu: Duration::new(
            time.tv_sec.try_into().unwrap_or_default(),
            u32::try_from(time.tv_nsec).unwrap_or_default(),
        ),
        pushed: usage.ru_nivcsw,
        loads: usage.ru_majflt,
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// One frame being timed, part by part.
pub struct Laps {
    begun: Instant,
    inner: Option<LapsInner>,
}

struct LapsInner {
    last: Instant,
    used: Used,
    parts: Vec<(&'static str, Duration)>,
}

impl Laps {
    pub fn start(timing: bool, begun: Instant) -> Self {
        let inner = if timing {
            let last = Instant::now();
            Some(LapsInner {
                last,
                used: used(),
                parts: Vec::with_capacity(5),
            })
        } else {
            None
        };
        Self { begun, inner }
    }

    /// The part called `name` ends here.
    pub fn lap(&mut self, name: &'static str) {
        if let Some(inner) = &mut self.inner {
            let now = Instant::now();
            inner.parts.push((name, now - inner.last));
            inner.last = now;
        }
    }
}

pub struct Watch {
    timing: bool,
    slow: VecDeque<SlowFrame>,
    pending: VecDeque<PendingSlow>,
    woken: [u64; WHYS.len()],
    since_frame: [u64; WHYS.len()],
    all: u64,
    since: Instant,
    told: bool,
}

/// A slow frame waiting for the GPU sample of the draw that submitted it.
struct PendingSlow {
    frame: SlowFrame,
    draw: DrawTiming,
    waited: u8,
}

const GPU_WAIT_FRAMES: u8 = 16;

/// Formats draw sub-phases for the slow frame warning.
fn draw_summary(parts: &[(String, f64)]) -> String {
    parts
        .iter()
        .map(|(name, ms)| format!("{name} {ms:.1}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn timing_from_env(value: Option<&str>) -> bool {
    match value {
        None => false,
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "off" | "no"
        ),
    }
}

impl Default for Watch {
    fn default() -> Self {
        Self::new(false)
    }
}

impl Watch {
    pub fn from_env() -> Self {
        let value = std::env::var(TIMING_ENV).ok();
        Self::new(timing_from_env(value.as_deref()))
    }

    pub fn new(timing: bool) -> Self {
        Self {
            timing,
            slow: VecDeque::new(),
            pending: VecDeque::new(),
            woken: [0; WHYS.len()],
            since_frame: [0; WHYS.len()],
            all: 0,
            since: Instant::now(),
            told: false,
        }
    }

    pub fn timing(&self) -> bool {
        self.timing
    }

    /// How long the frame took. Remembers it if that was too long.
    pub fn discard(&mut self, laps: Laps) -> Duration {
        let took = laps.begun.elapsed();
        if self.timing {
            self.since_frame = [0; WHYS.len()];
        }
        took
    }

    pub fn finish(&mut self, laps: Laps, up: Duration, draw: Option<DrawTiming>) -> Duration {
        let took = laps.begun.elapsed();
        if !self.timing {
            return took;
        }
        self.flush_ready();
        if took < SLOW {
            self.since_frame = [0; WHYS.len()];
            return took;
        }
        let wakes = self.take_wakes();
        let now = used();
        let inner = laps.inner.expect("timed frames have laps");
        let frame = SlowFrame {
            at: up.as_secs_f64(),
            ms: ms(took),
            cpu_ms: ms(now.cpu.saturating_sub(inner.used.cpu)),
            pushed_aside: now.pushed.saturating_sub(inner.used.pushed),
            loads: now.loads.saturating_sub(inner.used.loads),
            parts: inner
                .parts
                .into_iter()
                .map(|(name, took)| (name.to_string(), ms(took)))
                .collect(),
            wakes,
            draw: Vec::new(),
        };
        match draw {
            Some(draw) if draw.gpu_pending() => {
                self.pending.push_back(PendingSlow {
                    frame,
                    draw,
                    waited: 0,
                });
            }
            draw => self.emit(frame, draw.as_ref()),
        }
        took
    }

    /// Logs slow frames whose GPU sample has arrived, or that waited long enough.
    pub fn flush_draw_logs(&mut self) {
        self.flush_ready();
    }

    fn flush_ready(&mut self) {
        while let Some(mut pending) = self.pending.pop_front() {
            if pending.draw.gpu_pending() {
                pending.waited = pending.waited.saturating_add(1);
                if pending.waited < GPU_WAIT_FRAMES {
                    self.pending.push_front(pending);
                    break;
                }
            }
            let draw = Some(pending.draw);
            self.emit(pending.frame, draw.as_ref());
        }
    }

    fn emit(&mut self, mut frame: SlowFrame, draw: Option<&DrawTiming>) {
        frame.draw = draw.map(|timing| timing.to_ms()).unwrap_or_default();
        let draw = draw_summary(&frame.draw);
        if draw.is_empty() {
            warn!(
                "slow frame {:.1} ms ({} ms CPU), worked so far pushed aside {} times, {} loads: {:.1?}, woken by {:?}",
                frame.ms, frame.cpu_ms, frame.pushed_aside, frame.loads, frame.parts, frame.wakes
            );
        } else {
            warn!(
                "slow frame {:.1} ms ({} ms CPU), worked so far pushed aside {} times, {} loads: {:.1?}, woken by {:?}, draw: [{}]",
                frame.ms,
                frame.cpu_ms,
                frame.pushed_aside,
                frame.loads,
                frame.parts,
                frame.wakes,
                draw
            );
        }
        if self.slow.len() == KEPT {
            self.slow.pop_front();
        }
        self.slow.push_back(frame);
    }

    fn take_wakes(&mut self) -> Vec<(String, u64)> {
        let wakes = self
            .since_frame
            .iter()
            .enumerate()
            .filter(|(_, count)| **count > 0)
            .map(|(i, count)| (WHYS[i].to_string(), *count))
            .collect();
        self.since_frame = [0; WHYS.len()];
        wakes
    }

    fn wake_summary(&self) -> Vec<(String, u64)> {
        let counted: u64 = self.woken.iter().sum();
        let mut by: Vec<(String, u64)> = WHYS
            .iter()
            .zip(self.woken)
            .filter(|(_, count)| count > &0)
            .map(|(name, count)| ((*name).to_string(), count))
            .collect();
        let other = self.all.saturating_sub(counted);
        if other > 0 {
            by.push(("other".into(), other));
        }
        by
    }

    pub fn slow(&self) -> Vec<SlowFrame> {
        self.slow.iter().cloned().collect()
    }

    #[inline]
    pub fn woke(&mut self, why: Why) {
        if !self.timing {
            return;
        }
        let index = why as usize;
        self.woken[index] += 1;
        self.since_frame[index] += 1;
    }

    /// Once for every turn of the event loop.
    pub fn turn(&mut self) {
        if !self.timing {
            return;
        }
        self.all += 1;
        // The clock is only asked now and then.
        if !self.all.is_multiple_of(256) {
            return;
        }
        let time = self.since.elapsed();
        if time < Duration::from_secs(1) {
            return;
        }
        let each = (self.all as f64 / time.as_secs_f64()) as u64;
        if each >= SPINNING {
            if !self.told {
                let by = self.wake_summary();
                warn!("woken {each} times a second, of {} by: {by:?}", self.all);
            }
            self.told = true;
        } else {
            self.told = false;
        }
        self.all = 0;
        self.woken = [0; WHYS.len()];
        self.since = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slow_frames_are_kept_with_what_they_did() {
        let mut watch = Watch::new(true);
        watch.finish(Laps::start(true, Instant::now()), Duration::ZERO, None);
        assert!(watch.slow().is_empty());

        watch.woke(Why::Timer);
        let mut laps = Laps::start(true, Instant::now());
        std::thread::sleep(Duration::from_millis(25));
        laps.lap("wait");
        watch.finish(laps, Duration::from_secs(3), None);
        let slow = watch.slow();
        assert_eq!((slow.len(), slow[0].parts[0].0.as_str()), (1, "wait"));
        assert_eq!(slow[0].wakes, [("timers".to_string(), 1)]);
        // It slept, so it did not work.
        assert!(slow[0].ms >= 25.0 && slow[0].cpu_ms < 15.0, "{slow:?}");

        for _ in 0..KEPT + 3 {
            let mut laps = Laps::start(true, Instant::now());
            laps.begun -= SLOW;
            watch.finish(laps, Duration::ZERO, None);
        }
        assert_eq!(watch.slow().len(), KEPT);
    }

    #[test]
    fn slow_frames_are_off_without_timing() {
        let mut watch = Watch::new(false);
        watch.woke(Why::Input);
        let mut laps = Laps::start(false, Instant::now());
        laps.begun -= Duration::from_secs(1);
        laps.lap("work");
        watch.finish(laps, Duration::ZERO, None);
        assert!(watch.slow().is_empty());
        watch.turn();
        assert_eq!(watch.all, 0);
    }

    #[test]
    fn first_frame_is_not_counted_as_slow() {
        let mut watch = Watch::new(true);
        watch.woke(Why::Timer);
        let laps = Laps::start(true, Instant::now() - SLOW);
        assert!(watch.discard(laps) >= SLOW);
        assert!(watch.slow().is_empty());
        assert_eq!(watch.since_frame, [0; WHYS.len()]);
    }

    #[test]
    fn flood_summary_names_sources_and_other() {
        let mut watch = Watch::new(true);
        watch.woke(Why::Timer);
        watch.woke(Why::Timer);
        watch.woke(Why::Device);
        watch.all = 10;
        let by = watch.wake_summary();
        assert!(by.contains(&("timers".to_string(), 2)), "{by:?}");
        assert!(by.contains(&("devices".to_string(), 1)), "{by:?}");
        assert!(by.contains(&("other".to_string(), 7)), "{by:?}");

        watch.all = 3;
        let by = watch.wake_summary();
        assert!(!by.iter().any(|(name, _)| name == "other"), "{by:?}");
    }

    #[test]
    fn slow_frame_records_draw_phases() {
        let mut watch = Watch::new(true);
        let mut laps = Laps::start(true, Instant::now());
        laps.begun -= SLOW;
        let mut draw = DrawTiming::new();
        draw.add("encode", Duration::from_micros(1500));
        draw.add("render_wait", Duration::from_millis(22));
        draw.add("encode", Duration::from_micros(500));
        watch.finish(laps, Duration::ZERO, Some(draw));
        let slow = watch.slow();
        assert_eq!(
            slow[0].draw,
            vec![
                ("encode".to_string(), 2.0),
                ("render_wait".to_string(), 22.0),
            ]
        );
        assert_eq!(draw_summary(&slow[0].draw), "encode 2.0, render_wait 22.0");
        assert!(slow[0].draw.iter().all(|(name, _)| name != "gpu"));
    }

    #[test]
    fn draw_gpu_waits_for_its_own_frame() {
        use knead_render::timing::DrawScope;

        let mut watch = Watch::new(true);
        let mut laps = Laps::start(true, Instant::now());
        laps.begun -= SLOW;
        let mut draw = DrawTiming::new();
        draw.add("encode", Duration::from_millis(1));
        draw.expect_gpu();
        watch.finish(laps, Duration::ZERO, Some(draw.clone()));
        assert!(watch.slow().is_empty());

        // The sample is read while a later draw is active.
        let later = DrawScope::start();
        draw.gpu_done(Some(2.5));
        let later = later.finish();
        assert!(later.to_ms().iter().all(|(name, _)| name != "gpu"));

        watch.flush_draw_logs();
        let slow = watch.slow();
        assert_eq!(slow.len(), 1);
        let (name, gpu) = slow[0].draw.last().expect("gpu phase");
        assert_eq!(name, "gpu");
        assert!((gpu - 2.5).abs() < 0.001, "{gpu}");
    }

    #[test]
    fn timing_is_opt_in() {
        assert!(!timing_from_env(None));
        assert!(!timing_from_env(Some("")));
        assert!(!timing_from_env(Some("0")));
        assert!(!timing_from_env(Some("off")));
        assert!(!timing_from_env(Some("FALSE")));
        assert!(timing_from_env(Some("1")));
        assert!(timing_from_env(Some("on")));
    }
}
