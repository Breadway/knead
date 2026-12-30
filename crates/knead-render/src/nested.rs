//! Runs Knead in a window on another desktop.

use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf, format::FormatSet},
        egl::{self, EGLDevice},
        renderer::{
            Bind, Color32F, ExportMem, ImportDma, ImportMem, ImportMemWl, Offscreen,
            damage::OutputDamageTracker,
            element::Id,
            gles::{GlesRenderer, GlesTarget, GlesTexProgram, GlesTexture},
            utils::CommitCounter,
        },
        winit::{self, WinitEventLoop, WinitGraphicsBackend},
    },
    input::pointer::CursorIcon,
    output::Output,
    reexports::wayland_server::protocol::wl_shm,
    utils::{Physical, Rectangle, Size},
};

use crate::{
    colour::clear_to_hdr,
    scene::{Drawable, Effects, Final, Item, SceneBuilder},
    shaders::{Rows, Shaders},
    timer::GpuTimer,
};

pub struct Nested {
    // Drop the Vulkan surface before the window it borrows.
    vulkan: Option<crate::vulkan::Vulkan>,
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    scene: SceneBuilder,
    output: Output,
    timer: Option<GpuTimer>,
    /// Set by `KNEAD_HDR=1`: show HDR10 PQ in the window, for testing.
    hdr: bool,
    final_program: Option<GlesTexProgram>,
}

impl Nested {
    /// Opens the window. `output` must match its size before the first frame.
    pub fn open(output: &Output) -> Result<(Self, WinitEventLoop)> {
        let (mut backend, events) =
            winit::init::<GlesRenderer>().map_err(|e| anyhow!("could not open a window: {e}"))?;
        backend.window().set_title("Knead");
        let scene = SceneBuilder::new(backend.renderer()).context("a shader did not compile")?;
        let vulkan = if std::env::var_os("KNEAD_RENDERER").is_some_and(|v| v == "vulkan") {
            // SAFETY: backend owns the window and display until after vulkan drops.
            Some(unsafe { crate::vulkan::Vulkan::new(&backend)? })
        } else {
            None
        };
        let timer = if vulkan.is_none() {
            GpuTimer::new(backend.renderer())
        } else {
            None
        };
        Ok((
            Self {
                vulkan,
                backend,
                damage: OutputDamageTracker::from_output(output),
                scene,
                output: output.clone(),
                timer,
                hdr: std::env::var_os("KNEAD_HDR").is_some_and(|v| v == "1"),
                final_program: None,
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

    pub(crate) fn import(&mut self, pixels: &[u8], size: (i32, i32)) -> Result<GlesTexture> {
        let renderer = self.backend.renderer();
        Ok(renderer.import_memory(pixels, Fourcc::Abgr8888, size.into(), false)?)
    }

    /// There is only one picture here, whatever it is called.
    pub(crate) fn scenes(&mut self) -> impl Iterator<Item = (&str, &mut SceneBuilder)> {
        std::iter::once(("", &mut self.scene))
    }

    pub(crate) fn workshop(&mut self) -> (&mut GlesRenderer, &mut SceneBuilder) {
        (self.backend.renderer(), &mut self.scene)
    }

    pub(crate) fn vulkan(&self) -> Option<&crate::vulkan::Vulkan> {
        self.vulkan.as_ref()
    }

    pub(crate) fn vk_copy(
        &mut self,
        elements: &[Drawable],
        scale: f64,
        region: Rectangle<i32, Physical>,
        screen: Size<i32, Physical>,
    ) -> Option<Result<Vec<u8>>> {
        self.vulkan.as_ref().map(|vk| {
            vk.copy(
                self.backend.renderer(),
                elements,
                scale,
                self.scene.effects.clear,
                region,
                screen,
            )
        })
    }

    /// Average and worst GPU milliseconds per frame since the last call.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        if let Some(vk) = &mut self.vulkan {
            return vk.times();
        }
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
        let formats = renderer.dmabuf_formats();
        if self.vulkan.as_ref().is_some_and(|v| v.direct()) {
            // The Vulkan importer handles one plane. Prefer linear RGB to
            // compressed modifiers with a separate metadata plane.
            let linear: FormatSet = formats
                .iter()
                .filter(|f| {
                    f.modifier == smithay::backend::allocator::Modifier::Linear
                        && matches!(
                            f.code,
                            Fourcc::Argb8888
                                | Fourcc::Xrgb8888
                                | Fourcc::Abgr8888
                                | Fourcc::Xbgr8888
                        )
                })
                .copied()
                .collect();
            if linear.iter().next().is_some() {
                return (linear, node);
            }
        }
        (formats, node)
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.backend.renderer().import_dmabuf(buffer, None).is_ok()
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
        if let Some(vk) = &mut self.vulkan {
            let screen = self.backend.window_size();
            if screen.w <= 0 || screen.h <= 0 {
                return Ok(false);
            }
            let hdr = self.hdr && picture.is_none();
            let elements = self.scene.build_for(
                self.backend.renderer(),
                items,
                scale,
                screen,
                Rows { sign: 1, offset: 0 },
                hdr,
                true,
            );
            let age = usize::from(picture.is_none() && vk.current(screen, hdr));
            if self.damage.damage_output(age, &elements)?.0.is_none() {
                return Ok(false);
            }
            let result = vk.draw(
                &mut self.backend,
                &elements,
                scale,
                self.scene.effects.clear,
                hdr,
                picture,
            );
            if result.is_err() {
                self.damage = OutputDamageTracker::from_output(&self.output);
                vk.invalidate();
            }
            return result;
        }
        let age = self.buffer_age()?;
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
            let (renderer, mut target) = self.backend.bind().context("no drawing surface")?;
            let elements = self.scene.build(renderer, items, scale, screen, rows, true);
            let mut picture_tex: GlesTexture =
                renderer.create_buffer(Fourcc::Abgr16161616f, (w, h).into())?;
            let mut offscreen = OutputDamageTracker::new(
                (w, h),
                smithay::utils::Scale::from(scale),
                smithay::utils::Transform::Normal,
            );
            {
                let mut bound = renderer.bind(&mut picture_tex)?;
                offscreen
                    .render_output(
                        renderer,
                        &mut bound,
                        0,
                        &elements,
                        clear_to_hdr(self.scene.effects.clear),
                    )
                    .map_err(|e| anyhow!("drawing failed: {e}"))?;
            }
            let out = [Drawable::Final(Final {
                id: Id::new(),
                commit: CommitCounter::default(),
                texture: picture_tex,
                area: Rectangle::from_size((w, h).into()),
                program,
            })];
            if let Some(timer) = &mut self.timer {
                timer.begin();
            }
            let result = self
                .damage
                .render_output(renderer, &mut target, 0, &out, Color32F::BLACK);
            if let Some(timer) = &mut self.timer {
                timer.end(result.is_ok());
            }
            result
                .map(|r| r.damage.cloned())
                .map_err(|e| anyhow!("drawing failed: {e}"))?
        } else {
            let (renderer, mut target) = self.backend.bind().context("no drawing surface")?;
            let elements = self
                .scene
                .build(renderer, items, scale, screen, rows, false);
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
                    self.scene.effects.clear,
                )
                .map(|r| r.damage.cloned());
            if let Some(timer) = &mut self.timer {
                timer.end(matches!(result, Ok(Some(_))));
            }
            let damage = result.map_err(|e| anyhow!("drawing failed: {e}"))?;
            if let Some(picture) = picture {
                *picture = Some(read_back(renderer, &target, screen)?);
            }
            damage
        };
        let Some(damage) = damage else {
            return Ok(false);
        };
        if copied {
            self.attach();
        }
        self.backend
            .submit(Some(&damage))
            .context("could not show the frame")?;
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
