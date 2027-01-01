//! Runs Knead in a window on another desktop.

use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf, format::FormatSet},
        egl::{self, EGLDevice},
        renderer::{
            Bind, Color32F, ExportMem, ImportDma, ImportMemWl, Offscreen,
            damage::OutputDamageTracker,
            element::Id,
            gles::{GlesRenderer, GlesTarget, GlesTexProgram, GlesTexture},
            utils::CommitCounter,
        },
        winit::{self, WinitEventLoop, WinitGraphicsBackend},
    },
    input::pointer::CursorIcon,
    output::Output,
    reexports::{wayland_server::protocol::wl_shm, winit::window::Window},
    utils::{Physical, Rectangle, Size},
};

use crate::{
    colour::clear_to_hdr,
    gfx::Gfx,
    scene::{Drawable, Effects, Final, Item, SceneBuilder},
    shaders::{Rows, Shaders},
    timer::GpuTimer,
    timing,
    vulkan::VkNested,
};

pub struct Nested(Kind);

enum Kind {
    Gles(Box<GlesNested>),
    Vulkan(Box<VkNested>),
}

macro_rules! both {
    ($self:ident, $inner:ident => $does:expr) => {
        match &$self.0 {
            Kind::Gles($inner) => $does,
            Kind::Vulkan($inner) => $does,
        }
    };
    (mut $self:ident, $inner:ident => $does:expr) => {
        match &mut $self.0 {
            Kind::Gles($inner) => $does,
            Kind::Vulkan($inner) => $does,
        }
    };
}

struct GlesNested {
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    scene: SceneBuilder<GlesRenderer>,
    output: Output,
    timer: Option<GpuTimer>,
    /// Set by `KNEAD_HDR=1`: show HDR10 PQ in the window, for testing.
    hdr: bool,
    final_program: Option<GlesTexProgram>,
}

impl Nested {
    /// Opens the window. `output` must match its size before the first frame.
    /// `KNEAD_RENDERER=vulkan` draws it with Vulkan instead of OpenGL ES.
    pub fn open(output: &Output) -> Result<(Self, WinitEventLoop)> {
        let hdr = std::env::var_os("KNEAD_HDR").is_some_and(|v| v == "1");
        let (kind, events) = if std::env::var_os("KNEAD_RENDERER").is_some_and(|v| v == "vulkan") {
            let (window, events) = VkNested::open(hdr)?;
            (Kind::Vulkan(Box::new(window)), events)
        } else {
            let (window, events) = GlesNested::open(output, hdr)?;
            (Kind::Gles(Box::new(window)), events)
        };
        let this = Self(kind);
        this.window().set_title("Knead");
        Ok((this, events))
    }

    fn window(&self) -> &dyn Window {
        both!(self, w => w.backend.window())
    }

    pub fn size(&self) -> Size<i32, Physical> {
        both!(self, w => w.backend.window_size())
    }

    pub fn scale(&self) -> f64 {
        both!(self, w => w.backend.scale_factor())
    }

    /// Change how every window looks. The next frame is drawn whole.
    pub fn set_effects(&mut self, effects: Effects) {
        both!(mut self, w => if w.scene.effects != effects {
            w.scene.effects = effects;
            w.redo();
        });
    }

    pub(crate) fn blurs(&self) -> u64 {
        both!(self, w => w.scene.blurs())
    }

    /// Average and worst GPU milliseconds per frame since the last call.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        match &mut self.0 {
            Kind::Gles(w) => {
                let timer = w.timer.as_mut()?;
                w.backend.renderer().with_context(|_| timer.take()).ok()
            }
            Kind::Vulkan(w) => Some(w.backend.renderer().take_times()),
        }
    }

    /// Ask for one redraw, when the outer desktop is ready for it.
    pub fn request_redraw(&self) {
        self.window().request_redraw();
    }

    pub fn set_cursor(&self, icon: Option<CursorIcon>) {
        self.window().set_cursor_visible(icon.is_some());
        if let Some(icon) = icon {
            self.window().set_cursor(icon.into());
        }
    }

    pub fn shm_formats(&mut self) -> Vec<wl_shm::Format> {
        both!(mut self, w => w.backend.renderer().shm_formats().collect())
    }

    /// The formats apps can share without copying, and the GPU to use.
    pub fn dmabuf_formats(&mut self) -> (FormatSet, Option<u64>) {
        match &mut self.0 {
            Kind::Gles(w) => {
                let renderer = w.backend.renderer();
                let node = EGLDevice::device_for_display(renderer.egl_context().display())
                    .ok()
                    .and_then(|device| device.try_get_render_node().ok().flatten())
                    .map(|node| node.dev_id());
                (renderer.dmabuf_formats(), node)
            }
            Kind::Vulkan(w) => {
                let renderer = w.backend.renderer();
                (renderer.dmabuf_formats(), renderer.node())
            }
        }
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        both!(mut self, w => w.backend.renderer().import_dmabuf(buffer, None).is_ok())
    }

    /// Draw what changed since the last frame. Returns false, without
    /// touching the display, if nothing did.
    /// With `picture`, everything is drawn, and copied there: rows from the
    /// top, blue first.
    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        both!(mut self, w => w.draw(items, scale, picture))
    }

    /// There is only one picture here, whatever it is called.
    pub(crate) fn work<T>(&mut self, job: impl Job<T>) -> T {
        both!(mut self, w => job.run(w.backend.renderer(), &mut w.scene))
    }
}

/// Something to do with whichever renderer there is.
pub(crate) trait Job<T> {
    fn run<R: Gfx>(self, renderer: &mut R, scene: &mut SceneBuilder<R>) -> T;
}

impl GlesNested {
    fn open(output: &Output, hdr: bool) -> Result<(Self, WinitEventLoop)> {
        let (mut backend, events) =
            winit::init::<GlesRenderer>().map_err(|e| anyhow!("could not open a window: {e}"))?;
        let scene = SceneBuilder::new(backend.renderer()).context("a shader did not compile")?;
        let timer = GpuTimer::new(backend.renderer());
        let this = Self {
            backend,
            damage: OutputDamageTracker::from_output(output),
            scene,
            output: output.clone(),
            timer,
            hdr,
            final_program: None,
        };
        Ok((this, events))
    }

    /// Draw the next frame whole.
    fn redo(&mut self) {
        self.damage = OutputDamageTracker::from_output(&self.output);
    }

    /// Attach the window to the graphics context. Reading an app's buffer, or
    /// reading a picture back, leaves it detached, and EGL then refuses both
    /// to say how old the buffer is and to show it.
    fn attach(&mut self) -> bool {
        let surface = self.backend.egl_surface().get_surface_handle();
        let context = self.backend.renderer().egl_context();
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
        attached != egl::ffi::egl::FALSE
    }

    /// How many frames old the next buffer is, or 0 if it must be redrawn whole.
    fn buffer_age(&mut self) -> Result<usize> {
        // Applies any pending resize, which has to come before attaching.
        drop(self.backend.bind().context("no drawing surface")?);
        if !self.attach() {
            return Ok(0);
        }
        Ok(self.backend.buffer_age().unwrap_or(0))
    }

    fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        let age = {
            let at = timing::now();
            let age = self.buffer_age()?;
            timing::done("acquire", at);
            age
        };
        let copied = picture.is_some();
        let age = if copied { 0 } else { age };
        let screen = self.backend.window_size();
        // A window's framebuffer starts at the bottom.
        let rows = Rows {
            sign: -1,
            offset: screen.h,
        };
        let hdr = self.hdr && !copied;
        if hdr && self.final_program.is_none() {
            self.final_program = Some(Shaders::compile_final(self.backend.renderer())?);
        }
        let damage = if hdr {
            let program = self.final_program.as_ref().expect("just made").clone();
            let (w, h) = (screen.w.max(1), screen.h.max(1));
            let (renderer, mut target) = {
                let at = timing::now();
                let bound = self.backend.bind().context("no drawing surface")?;
                timing::done("acquire", at);
                bound
            };
            let at = timing::now();
            let elements = self.scene.build(renderer, items, scale, screen, rows, true);
            timing::done("dmabuf", at);
            let mut picture_tex: GlesTexture =
                renderer.create_buffer(Fourcc::Abgr16161616f, (w, h).into())?;
            let mut offscreen = OutputDamageTracker::new(
                (w, h),
                smithay::utils::Scale::from(scale),
                smithay::utils::Transform::Normal,
            );
            {
                let mut bound = renderer.bind(&mut picture_tex)?;
                let at = timing::now();
                let drawn = offscreen
                    .render_output(
                        renderer,
                        &mut bound,
                        0,
                        &elements,
                        clear_to_hdr(self.scene.effects.clear),
                    )
                    .map_err(|e| anyhow!("drawing failed: {e}"));
                timing::done("encode", at);
                drawn?;
            }
            let out = [Drawable::Final(Final {
                id: Id::new(),
                commit: CommitCounter::default(),
                texture: picture_tex,
                area: Rectangle::from_size((w, h).into()),
                program,
                rows,
            })];
            if let Some(timer) = &mut self.timer {
                timer.begin();
            }
            let at = timing::now();
            let result = self
                .damage
                .render_output(renderer, &mut target, 0, &out, Color32F::BLACK);
            timing::done("encode", at);
            if let Some(timer) = &mut self.timer {
                timer.end(result.is_ok());
            }
            result
                .map(|r| r.damage.cloned())
                .map_err(|e| anyhow!("drawing failed: {e}"))?
        } else {
            let (renderer, mut target) = {
                let at = timing::now();
                let bound = self.backend.bind().context("no drawing surface")?;
                timing::done("acquire", at);
                bound
            };
            let at = timing::now();
            let elements = self
                .scene
                .build(renderer, items, scale, screen, rows, false);
            timing::done("dmabuf", at);
            if let Some(timer) = &mut self.timer {
                timer.begin();
            }
            let at = timing::now();
            let result = self
                .damage
                .render_output(
                    renderer,
                    &mut target,
                    age,
                    &elements,
                    self.scene.effects.clear,
                )
                .map(|r| r.damage.cloned());
            timing::done("encode", at);
            if let Some(timer) = &mut self.timer {
                timer.end(matches!(result, Ok(Some(_))));
            }
            let damage = result.map_err(|e| anyhow!("drawing failed: {e}"))?;
            if let Some(picture) = picture {
                let at = timing::now();
                *picture = Some(read_back(renderer, &target, screen)?);
                timing::done("read", at);
            }
            damage
        };
        let Some(damage) = damage else {
            return Ok(false);
        };
        if copied {
            self.attach();
        }
        let at = timing::now();
        let shown = self.backend.submit(Some(&damage));
        timing::done("present", at);
        shown.context("could not show the frame")?;
        Ok(true)
    }
}
fn read_back(
    renderer: &mut GlesRenderer,
    target: &GlesTarget<'_>,
    size: Size<i32, Physical>,
) -> Result<Vec<u8>> {
    let region = Rectangle::from_size((size.w, size.h).into());
    let copy = renderer.copy_framebuffer(target, region, Fourcc::Argb8888)?;
    let bytes = renderer.map_texture(&copy)?;
    let row = (size.w * 4) as usize;
    // The framebuffer starts at the bottom.
    let mut picture = Vec::with_capacity(row * size.h as usize);
    for line in bytes.chunks_exact(row).take(size.h as usize).rev() {
        picture.extend_from_slice(line);
    }
    Ok(picture)
}
