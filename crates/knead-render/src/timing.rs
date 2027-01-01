//! Optional timing of the parts of a draw, when KNEAD_FRAME_TIMING is on.

use std::cell::RefCell;
use std::time::{Duration, Instant};

/// Named wall time inside one draw, summed when a phase happens more than once.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DrawTiming {
    parts: Vec<(&'static str, Duration)>,
}

impl DrawTiming {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: &'static str, took: Duration) {
        if let Some((_, total)) = self.parts.iter_mut().find(|(phase, _)| *phase == name) {
            *total += took;
        } else {
            self.parts.push((name, took));
        }
    }

    pub fn parts(&self) -> &[(&'static str, Duration)] {
        &self.parts
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub fn to_ms(&self) -> Vec<(String, f64)> {
        self.parts
            .iter()
            .map(|(name, took)| ((*name).to_string(), took.as_secs_f64() * 1000.0))
            .collect()
    }

    /// Compact form for the slow frame warning: names in first-seen order.
    pub fn summary(&self) -> String {
        self.parts
            .iter()
            .map(|(name, took)| format!("{name} {:.1}", took.as_secs_f64() * 1000.0))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

thread_local! {
    static CURRENT: RefCell<Option<DrawTiming>> = const { RefCell::new(None) };
}

/// Starts timing the parts of one draw on this thread. Dropping it stops
/// timing without returning anything; finish takes the results.
pub struct DrawScope {
    live: bool,
}

impl DrawScope {
    pub fn start() -> Self {
        CURRENT.with(|current| *current.borrow_mut() = Some(DrawTiming::new()));
        Self { live: true }
    }

    pub fn finish(mut self) -> DrawTiming {
        self.live = false;
        CURRENT.with(|current| current.borrow_mut().take().unwrap_or_default())
    }
}

impl Drop for DrawScope {
    fn drop(&mut self) {
        if self.live {
            CURRENT.with(|current| {
                current.borrow_mut().take();
            });
        }
    }
}

pub(crate) fn active() -> bool {
    CURRENT.with(|current| current.borrow().is_some())
}

/// The current time, but only when a draw timing is running.
pub(crate) fn now() -> Option<Instant> {
    active().then(Instant::now)
}

pub(crate) fn add(name: &'static str, took: Duration) {
    CURRENT.with(|current| {
        if let Some(timing) = current.borrow_mut().as_mut() {
            timing.add(name, took);
        }
    });
}

pub(crate) fn done(name: &'static str, at: Option<Instant>) {
    if let Some(at) = at {
        add(name, at.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_are_summed_in_first_seen_order() {
        let mut timing = DrawTiming::new();
        timing.add("encode", Duration::from_micros(250));
        timing.add("render_wait", Duration::from_micros(1500));
        timing.add("encode", Duration::from_micros(750));
        assert_eq!(
            timing.parts(),
            &[
                ("encode", Duration::from_micros(1000)),
                ("render_wait", Duration::from_micros(1500)),
            ]
        );
        assert_eq!(timing.summary(), "encode 1.0, render_wait 1.5");
        assert_eq!(
            timing.to_ms(),
            vec![
                ("encode".to_string(), 1.0),
                ("render_wait".to_string(), 1.5),
            ]
        );
    }

    #[test]
    fn a_scope_collects_only_while_running() {
        let scope = DrawScope::start();
        let at = now().expect("timing is on");
        add("dmabuf", Duration::from_millis(2));
        done("encode", Some(at));
        let timing = scope.finish();
        assert_eq!(timing.parts().len(), 2);
        assert!(timing.parts().iter().any(|(name, _)| *name == "dmabuf"));
        assert!(timing.parts().iter().any(|(name, _)| *name == "encode"));
        assert!(now().is_none());
    }

    #[test]
    fn dropping_a_scope_clears_it() {
        drop(DrawScope::start());
        assert!(!active());
    }
}
