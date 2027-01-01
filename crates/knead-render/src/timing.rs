//! Optional timing of the parts of a draw, when KNEAD_FRAME_TIMING is on.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
struct Inner {
    parts: Vec<(&'static str, Duration)>,
    pending_gpu: usize,
}

/// Named wall time inside one draw, summed when a phase happens more than once.
/// Clones share the same record so a later GPU timestamp can be added to the
/// draw that submitted it.
#[derive(Debug, Default, Clone)]
pub struct DrawTiming {
    inner: Rc<RefCell<Inner>>,
}

impl DrawTiming {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: &'static str, took: Duration) {
        add_part(&mut self.inner.borrow_mut(), name, took);
    }

    /// The submission has a Vulkan timestamp query waiting for its result.
    pub fn expect_gpu(&self) {
        self.inner.borrow_mut().pending_gpu += 1;
    }

    /// The submission failed before the result could be read.
    pub fn cancel_gpu(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.pending_gpu = inner.pending_gpu.saturating_sub(1);
    }

    /// Record the result of one timestamp query, if it was read.
    pub fn gpu_done(&self, ms: Option<f64>) {
        let mut inner = self.inner.borrow_mut();
        if let Some(ms) = ms {
            add_part(
                &mut inner,
                "gpu",
                Duration::from_secs_f64(ms.max(0.0) / 1000.0),
            );
        }
        inner.pending_gpu = inner.pending_gpu.saturating_sub(1);
    }

    pub fn gpu_pending(&self) -> bool {
        self.inner.borrow().pending_gpu > 0
    }

    pub fn parts(&self) -> Vec<(&'static str, Duration)> {
        self.inner.borrow().parts.clone()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.borrow().parts.is_empty()
    }

    pub fn to_ms(&self) -> Vec<(String, f64)> {
        self.inner
            .borrow()
            .parts
            .iter()
            .map(|(name, took)| ((*name).to_string(), took.as_secs_f64() * 1000.0))
            .collect()
    }

    /// Compact form for the slow frame warning: names in first-seen order.
    pub fn summary(&self) -> String {
        self.inner
            .borrow()
            .parts
            .iter()
            .map(|(name, took)| format!("{name} {:.1}", took.as_secs_f64() * 1000.0))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn add_part(inner: &mut Inner, name: &'static str, took: Duration) {
    if let Some((_, total)) = inner.parts.iter_mut().find(|(phase, _)| *phase == name) {
        *total += took;
    } else {
        inner.parts.push((name, took));
    }
}

thread_local! {
    static CURRENT: RefCell<Option<DrawTiming>> = const { RefCell::new(None) };
}

/// The record for the draw running on this thread, if timing is on.
pub(crate) fn current() -> Option<DrawTiming> {
    CURRENT.with(|current| current.borrow().clone())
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
        timing.add("encode", Duration::from_millis(1));
        timing.add("render_wait", Duration::from_millis(2));
        timing.add("encode", Duration::from_millis(3));
        let parts: Vec<_> = timing
            .parts()
            .into_iter()
            .map(|(name, took)| (name, took.as_secs_f64() * 1000.0))
            .collect();
        assert_eq!(parts, vec![("encode", 4.0), ("render_wait", 2.0)]);
        assert_eq!(
            timing.to_ms(),
            vec![
                ("encode".to_string(), 4.0),
                ("render_wait".to_string(), 2.0)
            ]
        );
        assert_eq!(timing.summary(), "encode 4.0, render_wait 2.0");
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

    #[test]
    fn gpu_result_goes_to_the_draw_that_submitted_it() {
        let first_scope = DrawScope::start();
        add("encode", Duration::from_millis(1));
        let first = first_scope.finish();
        first.expect_gpu();

        // The next frame's draw is running when the first frame's query is read.
        let second_scope = DrawScope::start();
        add("encode", Duration::from_millis(2));
        first.gpu_done(Some(6.5));
        let second = second_scope.finish();

        assert!(!first.gpu_pending());
        assert_eq!(
            first.to_ms(),
            vec![("encode".to_string(), 1.0), ("gpu".to_string(), 6.5)]
        );
        assert_eq!(second.to_ms(), vec![("encode".to_string(), 2.0)]);

        // A stats poll outside any draw still attaches to the right frame.
        let third_scope = DrawScope::start();
        let third = third_scope.finish();
        third.expect_gpu();
        third.gpu_done(Some(4.0));
        assert_eq!(third.to_ms(), vec![("gpu".to_string(), 4.0)]);
    }

    #[test]
    fn gpu_results_from_two_submissions_are_summed() {
        let scope = DrawScope::start();
        let timing = scope.finish();
        timing.expect_gpu();
        timing.expect_gpu();
        timing.gpu_done(Some(1.5));
        timing.gpu_done(Some(2.0));
        assert!(!timing.gpu_pending());
        assert_eq!(timing.to_ms(), vec![("gpu".to_string(), 3.5)]);
    }
}
