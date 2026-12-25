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

use crate::scene::{Item, SceneBuilder};

pub struct Nested {
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    scene: SceneBuilder,
}

impl Nested {
    /// Opens the window. `output` must match its size before the first frame.
    pub fn open(output: &Output) -> Result<(Self, WinitEventLoop)> {
        let (backend, events) =
            winit::init::<GlesRenderer>().map_err(|e| anyhow!("could not open a window: {e}"))?;
        backend.window().set_title("Knead");
        Ok((
            Self {
                backend,
                damage: OutputDamageTracker::from_output(output),
                scene: SceneBuilder::default(),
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
        let damage = {
            let (renderer, mut target) = self.backend.bind().context("no drawing surface")?;
            let elements = self.scene.build(renderer, items, scale);
            self.damage
                .render_output(
                    renderer,
                    &mut target,
                    age,
                    &elements,
                    [0.043, 0.063, 0.075, 1.0],
                )
                .map_err(|e| anyhow!("drawing failed: {e}"))?
                .damage
                .cloned()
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
