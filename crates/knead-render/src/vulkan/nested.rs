//! A window on another desktop, drawn with Vulkan.

use std::cell::Cell;

use anyhow::{Context, Result, anyhow};
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::EGLSurface,
        renderer::{Bind, Color32F, damage::OutputDamageTracker, element::Id, gles::GlesRenderer},
        winit::{self, WinitEventLoop, WinitGraphicsBackend},
    },
    utils::{Physical, Rectangle, Size, Transform},
};

use super::{Vulkan, gpu, window::Chain};
use crate::{
    colour::clear_to_hdr,
    gfx::Gfx,
    scene::{Drawable, Final, Item, SceneBuilder},
    shaders::Rows,
    timing,
};

thread_local! {
    /// Handed to Smithay while it opens the window.
    static READY: Cell<Option<Vulkan>> = const { Cell::new(None) };
}

/// Smithay always starts OpenGL ES for a window. Take its place, so that the
/// context and its shaders go again at once.
impl From<GlesRenderer> for Vulkan {
    fn from(_: GlesRenderer) -> Self {
        READY.take().expect("made before the window")
    }
}

/// Only here because Smithay asks for it. `Chain` has the window's pictures.
impl Bind<EGLSurface> for Vulkan {
    fn bind(&mut self, _: &mut EGLSurface) -> gpu::Result<super::VkTexture> {
        Err(gpu::Error::Cannot("draw with EGL"))
    }
}

pub(crate) struct VkNested {
    // Before the window it shows pictures on.
    chain: Chain,
    pub scene: SceneBuilder<Vulkan>,
    pub backend: WinitGraphicsBackend<Vulkan>,
    damage: OutputDamageTracker,
    /// What `damage` was made for.
    kept: (Size<i32, Physical>, f64),
    hdr: bool,
}

impl VkNested {
    pub fn open(hdr: bool) -> Result<(Self, WinitEventLoop)> {
        READY.set(Some(Vulkan::new(None)?));
        let opened = winit::init::<Vulkan>();
        let (mut backend, events) = opened.map_err(|e| anyhow!("could not open a window: {e}"))?;
        // SAFETY: gives back what OpenGL ES left behind, which is a lot.
        unsafe { libc::malloc_trim(0) };
        let gpu = backend.renderer().gpu.clone();
        // SAFETY: the window is dropped after this.
        let chain = unsafe { Chain::new(&gpu, backend.window())? };
        let scene = SceneBuilder::new(backend.renderer())?;
        let this = Self {
            chain,
            scene,
            backend,
            damage: OutputDamageTracker::new((0, 0), 1.0, Transform::Normal),
            kept: Default::default(),
            hdr,
        };
        Ok((this, events))
    }

    /// Draw the next frame whole.
    pub fn redo(&mut self) {
        self.kept = Default::default();
    }

    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        let screen = self.backend.window_size();
        if screen.is_empty() {
            return Ok(false);
        }
        let result = self.try_draw(items, scale, screen, picture);
        if result.is_err() {
            self.redo();
            self.chain.forget();
        }
        result
    }

    fn try_draw(
        &mut self,
        items: &[Item],
        scale: f64,
        screen: Size<i32, Physical>,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        if self.kept != (screen, scale) {
            self.damage = OutputDamageTracker::new(screen, scale, Transform::Normal);
            self.kept = (screen, scale);
        }
        let (mut target, age) = self.chain.next(screen)?;
        let age = if picture.is_some() { 0 } else { age };
        let hdr = self.hdr && picture.is_none();
        let renderer = self.backend.renderer();
        let rows = Rows {
            sign: -1,
            offset: screen.h,
        };
        let clear = self.scene.effects.clear;
        let at = timing::now();
        let elements = self.scene.build(renderer, items, scale, screen, rows, hdr);
        timing::done("dmabuf", at);
        let failed = |e| anyhow!("drawing failed: {e}");
        let drawn = if hdr {
            let size = (screen.w, screen.h).into();
            let mut light = renderer.canvas(Fourcc::Abgr16161616f, size)?;
            let mut whole = OutputDamageTracker::new(screen, scale, Transform::Normal);
            whole
                .render_output(renderer, &mut light, 0, &elements, clear_to_hdr(clear))
                .map_err(failed)?;
            let out = [Drawable::Final(Final {
                id: Id::new(),
                commit: Default::default(),
                texture: light,
                area: Rectangle::from_size(screen),
                program: (),
                rows,
            })];
            self.chain.guard(renderer);
            self.damage
                .render_output(renderer, &mut target, 0, &out, Color32F::BLACK)
        } else {
            self.chain.guard(renderer);
            self.damage
                .render_output(renderer, &mut target, age, &elements, clear)
        };
        let drawn = drawn.map(|r| r.damage.cloned());
        // Still set if there was nothing to draw.
        let renderer = self.backend.renderer();
        renderer.guard = None;
        let Some(damage) = drawn.map_err(failed)? else {
            return Ok(false);
        };
        if let Some(picture) = picture {
            let whole = Rectangle::from_size((screen.w, screen.h).into());
            let at = timing::now();
            let read = renderer.read(&target, whole);
            timing::done("read", at);
            *picture = Some(read?);
        }
        // Asks when to draw again.
        self.backend.window().pre_present_notify();
        self.chain
            .show(&damage)
            .context("could not show the frame")?;
        Ok(true)
    }
}
