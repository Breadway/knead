//! Measures how long the GPU spends on each frame.

use std::collections::VecDeque;

use smithay::backend::renderer::gles::{GlesRenderer, ffi};

/// Frames whose result has not come back yet. Past this, frames go untimed.
const MAX_PENDING: usize = 8;

pub(crate) struct GpuTimer {
    gl: ffi::Gles2,
    free: Vec<u32>,
    /// The query, and whether its frame was shown.
    pending: VecDeque<(u32, bool)>,
    running: Option<u32>,
    total_ms: f64,
    worst_ms: f64,
    frames: u32,
}

impl GpuTimer {
    pub fn new(renderer: &mut GlesRenderer) -> Option<Self> {
        let gl = renderer.with_context(|gl| gl.clone()).ok()?;
        let supported = renderer
            .egl_context()
            .is_current()
            .then(|| {
                // SAFETY: the context is current, and the string is static.
                unsafe {
                    let text = gl.GetString(ffi::EXTENSIONS);
                    (!text.is_null()).then(|| std::ffi::CStr::from_ptr(text.cast()))
                }
            })
            .flatten()
            .is_some_and(|all| {
                all.to_string_lossy()
                    .contains("GL_EXT_disjoint_timer_query")
            });
        supported.then_some(Self {
            gl,
            free: Vec::new(),
            pending: VecDeque::new(),
            running: None,
            total_ms: 0.0,
            worst_ms: 0.0,
            frames: 0,
        })
    }

    /// The renderer's context must be current, here and in every other method.
    pub fn begin(&mut self) {
        self.collect();
        if self.pending.len() >= MAX_PENDING {
            return;
        }
        // SAFETY: the context is current, as promised by the caller.
        unsafe {
            let query = self.free.pop().unwrap_or_else(|| {
                let mut query = 0;
                self.gl.GenQueriesEXT(1, &mut query);
                query
            });
            self.gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, query);
            self.running = Some(query);
        }
    }

    pub fn end(&mut self, shown: bool) {
        if let Some(query) = self.running.take() {
            // SAFETY: as above.
            unsafe { self.gl.EndQueryEXT(ffi::TIME_ELAPSED_EXT) };
            self.pending.push_back((query, shown));
        }
    }

    fn collect(&mut self) {
        while let Some((query, shown)) = self.pending.front().copied() {
            let (mut ready, mut nanoseconds) = (0, 0);
            // SAFETY: as above.
            unsafe {
                self.gl
                    .GetQueryObjectuivEXT(query, ffi::QUERY_RESULT_AVAILABLE_EXT, &mut ready);
                if ready == 0 {
                    return;
                }
                self.gl
                    .GetQueryObjectui64vEXT(query, ffi::QUERY_RESULT_EXT, &mut nanoseconds);
            }
            self.pending.pop_front();
            self.free.push(query);
            if shown {
                let ms = nanoseconds as f64 / 1e6;
                self.total_ms += ms;
                self.worst_ms = self.worst_ms.max(ms);
                self.frames += 1;
            }
        }
    }

    /// Average and worst since the last call.
    pub fn take(&mut self) -> (f64, f64) {
        self.collect();
        let result = (self.total_ms / f64::from(self.frames.max(1)), self.worst_ms);
        (self.total_ms, self.worst_ms, self.frames) = (0.0, 0.0, 0);
        result
    }
}
