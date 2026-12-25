//! Runs Knead in a window on another desktop.

use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::{dmabuf::Dmabuf, format::FormatSet},
        egl::{self, EGLDevice},
        renderer::{ImportDma, ImportMemWl, damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEventLoop, WinitGraphicsBackend},
    },
    input::pointer::CursorIcon,
    output::Output,
    reexports::wayland_server::protocol::wl_shm,
    utils::{Physical, Size},
};

use crate::{
    scene::{Effects, Item, SceneBuilder},
    shaders::Rows,
    timer::GpuTimer,
};

pub struct Nested {
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    scene: SceneBuilder,
    output: Output,
    timer: Option<GpuTimer>,
}

impl Nested {
    /// Opens the window. `output` must match its size before the first frame.
    pub fn open(output: &Output) -> Result<(Self, WinitEventLoop)> {
        let (mut backend, events) =
            winit::init::<GlesRenderer>().map_err(|e| anyhow!("could not open a window: {e}"))?;
        backend.window().set_title("Knead");
        let scene = SceneBuilder::new(backend.renderer()).context("a shader did not compile")?;
        let timer = GpuTimer::new(backend.renderer());
        Ok((
            Self {
                backend,
                damage: OutputDamageTracker::from_output(output),
                scene,
                output: output.clone(),
                timer,
            },
            events,
        ))
    }

    pub fn size(&self) -> Size<i32, Physical> {
        self.backend.window_size()
    }

    pub fn scale(&self) -> f64 {
        self.backend.scale_factor()
    }

    /// Change how every window looks. The next frame is drawn whole.
    pub fn set_effects(&mut self, effects: Effects) {
        if self.scene.effects != effects {
            self.scene.effects = effects;
            self.damage = OutputDamageTracker::from_output(&self.output);
        }
    }

    /// How many times a blur has been made, rather than reused.
    pub fn blurs(&self) -> u64 {
        self.scene.blurs()
    }

    /// Average and worst GPU milliseconds per frame since the last call.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        let timer = self.timer.as_mut()?;
        self.backend.renderer().with_context(|_| timer.take()).ok()
    }

    /// Ask for one redraw, when the outer desktop is ready for it.
    pub fn request_redraw(&self) {
        self.backend.window().request_redraw();
    }

    pub fn set_cursor(&self, icon: Option<CursorIcon>) {
        self.backend.window().set_cursor_visible(icon.is_some());
        if let Some(icon) = icon {
            self.backend.window().set_cursor(icon.into());
        }
    }

    pub fn shm_formats(&mut self) -> Vec<wl_shm::Format> {
        self.backend.renderer().shm_formats().collect()
    }

    /// The formats apps can share without copying, and the GPU to use.
    pub fn dmabuf_formats(&mut self) -> (FormatSet, Option<u64>) {
        let renderer = self.backend.renderer();
        let node = EGLDevice::device_for_display(renderer.egl_context().display())
            .ok()
            .and_then(|device| device.try_get_render_node().ok().flatten())
            .map(|node| node.dev_id());
        (renderer.dmabuf_formats(), node)
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.backend.renderer().import_dmabuf(buffer, None).is_ok()
    }

    /// How many frames old the next buffer is, or 0 if it must be redrawn whole.
    fn buffer_age(&mut self) -> Result<usize> {
        // Applies any pending resize, which has to come before the next step.
        drop(self.backend.bind().context("no drawing surface")?);
        let surface = self.backend.egl_surface().get_surface_handle();
        let context = self.backend.renderer().egl_context();
        // Reading an app's buffer leaves the window detached from the context,
        // and EGL only answers for a surface that is attached.
        // SAFETY: the handles belong to `self.backend`, which outlives the
        // call, and rendering only ever happens on this thread.
        let attached = unsafe {
            egl::ffi::egl::MakeCurrent(
                context.display().get_display_handle().handle,
                surface,
                surface,
                context.get_context_handle(),
            )
        };
        if attached == egl::ffi::egl::FALSE {
            return Ok(0);
        }
        Ok(self.backend.buffer_age().unwrap_or(0))
    }

    /// Draw what changed since the last frame. Returns false, without
    /// touching the display, if nothing did.
    pub fn draw(&mut self, items: &[Item], scale: f64) -> Result<bool> {
        let age = self.buffer_age()?;
        let screen = self.backend.window_size();
        // A window's framebuffer starts at the bottom.
        let rows = Rows {
            sign: -1,
            offset: screen.h,
        };
        let damage = {
            let (renderer, mut target) = self.backend.bind().context("no drawing surface")?;
            let elements = self.scene.build(renderer, items, scale, screen, rows);
            if let Some(timer) = &mut self.timer {
                timer.begin();
            }
            let result = self
                .damage
                .render_output(
                    renderer,
                    &mut target,
                    age,
                    &elements,
                    [0.043, 0.063, 0.075, 1.0],
                )
                .map(|r| r.damage.cloned());
            if let Some(timer) = &mut self.timer {
                timer.end(matches!(result, Ok(Some(_))));
            }
            result.map_err(|e| anyhow!("drawing failed: {e}"))?
        };
        let Some(damage) = damage else {
            return Ok(false);
        };
        self.backend
            .submit(Some(&damage))
            .context("could not show the frame")?;
        Ok(true)
    }
}
