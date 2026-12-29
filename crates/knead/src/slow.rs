//! Finds out why a frame took long, and what keeps Knead awake.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use knead_ipc::SlowFrame;
use tracing::warn;

/// Longer than this and a frame is missed at 60 Hz, with some room.
const SLOW: Duration = Duration::from_millis(20);
const KEPT: usize = 16;
/// Nothing useful needs the event loop this often in one second.
const SPINNING: u64 = 20_000;

/// What the event loop was woken by.
#[derive(Debug, Clone, Copy)]
pub enum Why {
    Apps,
    Input,
    Screen,
    Timer,
    Control,
}

const WHYS: [&str; 5] = ["apps", "input", "screen", "timers", "control socket"];

/// What the kernel knows of this thread.
#[derive(Debug, Clone, Copy, Default)]
struct Used {
    cpu: Duration,
    /// Times it had to make room for another program.
    pushed: i64,
    /// Times memory had to be read from the disk or swap.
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
        cpu: Duration::new(time.tv_sec as u64, time.tv_nsec as u32),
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
    last: Instant,
    used: Used,
    parts: Vec<(&'static str, Duration)>,
}

impl Laps {
    pub fn start() -> Self {
        let now = Instant::now();
        Self {
            begun: now,
            last: now,
            used: used(),
            parts: Vec::with_capacity(5),
        }
    }

    /// The part called `name` ends here.
    pub fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.parts.push((name, now - self.last));
        self.last = now;
    }
}

pub struct Watch {
    slow: VecDeque<SlowFrame>,
    woken: [u64; WHYS.len()],
    all: u64,
    since: Instant,
    told: bool,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            slow: VecDeque::new(),
            woken: [0; WHYS.len()],
            all: 0,
            since: Instant::now(),
            told: false,
        }
    }
}

impl Watch {
    /// How long the frame took. Remembers it if that was too long.
    pub fn finish(&mut self, laps: Laps, up: Duration) -> Duration {
        let took = laps.begun.elapsed();
        if took < SLOW {
            return took;
        }
        let now = used();
        let frame = SlowFrame {
            at: up.as_secs_f64(),
            ms: ms(took),
            cpu_ms: ms(now.cpu.saturating_sub(laps.used.cpu)),
            pushed_aside: now.pushed - laps.used.pushed,
            loads: now.loads - laps.used.loads,
            parts: laps
                .parts
                .into_iter()
                .map(|(name, time)| (name.to_owned(), ms(time)))
                .collect(),
        };
        warn!(
            "a frame took {:.0} ms, {:.0} of them working, pushed aside {} times, {} loads: {:.1?}",
            frame.ms, frame.cpu_ms, frame.pushed_aside, frame.loads, frame.parts
        );
        if self.slow.len() == KEPT {
            self.slow.pop_front();
        }
        self.slow.push_back(frame);
        took
    }

    pub fn slow(&self) -> Vec<SlowFrame> {
        self.slow.iter().cloned().collect()
    }

    pub fn woke(&mut self, why: Why) {
        self.woken[why as usize] += 1;
    }

    /// Once for every turn of the event loop.
    pub fn turn(&mut self) {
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
                let by: Vec<_> = WHYS.iter().zip(self.woken).collect();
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
        let mut watch = Watch::default();
        watch.finish(Laps::start(), Duration::ZERO);
        assert!(watch.slow().is_empty());

        let mut laps = Laps::start();
        std::thread::sleep(Duration::from_millis(25));
        laps.lap("wait");
        watch.finish(laps, Duration::from_secs(3));
        let slow = watch.slow();
        assert_eq!((slow.len(), slow[0].parts[0].0.as_str()), (1, "wait"));
        // It slept, so it did not work.
        assert!(slow[0].ms >= 25.0 && slow[0].cpu_ms < 15.0, "{slow:?}");

        for _ in 0..KEPT + 3 {
            let mut laps = Laps::start();
            laps.begun -= SLOW;
            watch.finish(laps, Duration::ZERO);
        }
        assert_eq!(watch.slow().len(), KEPT);
    }
}
