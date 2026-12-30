//! Where Knead draws: a window on another desktop, or a real screen.

use anyhow::{Context, Result};
use smithay::{
    backend::{
        allocator::{dmabuf::Dmabuf, format::FormatSet},
        renderer::gles::GlesRenderer,
    },
    input::pointer::CursorIcon,
    output::Mode,
    reexports::wayland_server::protocol::{wl_shm, wl_surface::WlSurface},
    utils::{Logical, Rectangle},
};

use crate::{
    copy::{Target, copy},
    nested::Nested,
    scene::{Effects, Item, Pointer, SceneBuilder},
    screen::Screen,
    shaders::Rows,
};

pub enum Display {
    Window(Box<Nested>),
    Screen(Box<Screen>),
}

macro_rules! both {
    ($self:ident, $inner:ident => $does:expr) => {
        match $self {
            Self::Window($inner) => $does,
            Self::Screen($inner) => $does,
        }
    };
}

/// Every method that takes `main` is about one picture, named after its main
/// screen. In a window there is only one, and the name is ignored.
impl Display {
    pub fn mode(&self, main: &str) -> Mode {
        match self {
            Self::Window(window) => Mode {
                size: window.size(),
                refresh: 60_000,
            },
            Self::Screen(screen) => screen.mode(main),
        }
    }

    pub fn scale(&self, main: &str) -> f64 {
        match self {
            Self::Window(window) => window.scale(),
            Self::Screen(screen) => screen.scale(main),
        }
    }

    /// A window's pointer is drawn by the desktop outside.
    pub fn draws_pointer(&self) -> bool {
        matches!(self, Self::Screen(_))
    }

    /// Whether HDR10 is on for a screen, or for any screen.
    pub fn hdr_on(&self, name: &str) -> bool {
        match self {
            Self::Window(_) => false,
            Self::Screen(screen) => screen.hdr_on(name),
        }
    }

    pub fn any_hdr(&self) -> bool {
        match self {
            Self::Window(_) => false,
            Self::Screen(screen) => screen.any_hdr(),
        }
    }

    /// The HDR limits of a screen that is showing HDR now.
    pub fn hdr_display_of(&self, name: &str) -> Option<crate::colour::HdrDisplay> {
        match self {
            Self::Window(_) => None,
            Self::Screen(screen) => screen.hdr_display_of(name),
        }
    }

    /// The HDR limits of the first screen showing HDR now.
    pub fn hdr_display(&self) -> Option<crate::colour::HdrDisplay> {
        match self {
            Self::Window(_) => None,
            Self::Screen(screen) => screen.hdr_display(),
        }
    }

    pub fn screen(&mut self) -> Option<&mut Screen> {
        match self {
            Self::Window(_) => None,
            Self::Screen(screen) => Some(screen),
        }
    }

    fn scene(&mut self, main: &str) -> Option<&mut SceneBuilder> {
        match self {
            Self::Window(window) => window.scenes().next().map(|(_, scene)| scene),
            Self::Screen(screen) => {
                let mut scenes = screen.scenes();
                scenes.find(|(name, _)| *name == main).map(|(_, s)| s)
            }
        }
    }

    pub fn set_cursor(&self, icon: Option<CursorIcon>) {
        if let Self::Window(window) = self {
            window.set_cursor(icon);
        }
    }

    pub fn set_effects(&mut self, effects: Effects) {
        both!(self, d => d.set_effects(effects));
    }

    /// Put up a new picture, in rows of red, green, blue and opacity. The
    /// one before stays below it until it is dropped.
    pub fn set_wallpaper(&mut self, main: &str, pixels: &[u8], size: (i32, i32)) -> Result<()> {
        let texture = both!(self, d => d.import(pixels, size))?;
        if let Some(scene) = self.scene(main) {
            scene.set_wallpaper(texture);
        }
        Ok(())
    }

    pub fn drop_old_wallpaper(&mut self, main: &str) {
        if let Some(scene) = self.scene(main) {
            scene.wallpapers.truncate(1);
        }
    }

    pub fn clear_wallpaper(&mut self, main: &str) {
        if let Some(scene) = self.scene(main) {
            scene.wallpapers.clear();
        }
    }

    /// How many times a blur has been made, rather than reused.
    pub fn blurs(&mut self) -> u64 {
        if let Self::Window(window) = self
            && let Some(vk) = window.vulkan()
        {
            return vk.blurs();
        }
        both!(self, d => d.scenes().map(|(_, scene)| scene.blurs()).sum())
    }

    /// Average and worst GPU milliseconds per frame since the last call.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        both!(self, d => d.take_gpu_times())
    }

    pub fn shm_formats(&mut self) -> Vec<wl_shm::Format> {
        both!(self, d => d.shm_formats())
    }

    /// The formats apps can share without copying, and the GPU to use.
    pub fn dmabuf_formats(&mut self) -> (FormatSet, Option<u64>) {
        both!(self, d => d.dmabuf_formats())
    }

    fn workshop(&mut self, main: &str) -> Option<(&mut GlesRenderer, &mut SceneBuilder)> {
        match self {
            Self::Window(window) => Some(window.workshop()),
            Self::Screen(screen) => screen.workshop(main),
        }
    }

    /// Copy part of a screen, starting at `corner`, in pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_screen(
        &mut self,
        main: &str,
        items: &[Item],
        scale: f64,
        pointer: bool,
        corner: (i32, i32),
        size: (i32, i32),
        mut target: Target,
    ) -> Result<()> {
        let screen = self.mode(main).size;
        let vulkan = matches!(self,Self::Window(w) if w.vulkan().is_some())
            && matches!(target, Target::Pixels(_));
        let (renderer, scene) = self.workshop(main).context("that screen is gone")?;
        let wanted = |i: &&Item| pointer || !matches!(i, Item::Pointer(_));
        let items: Vec<Item> = items.iter().filter(wanted).cloned().collect();
        let clear = scene.effects.clear;
        let elements = scene.build_for(
            renderer,
            &items,
            scale,
            screen,
            Rows { sign: 1, offset: 0 },
            false,
            vulkan,
        );
        let region = Rectangle::new(corner.into(), size.into());
        if let Self::Window(window) = self
            && let Target::Pixels(out) = &mut target
            && let Some(result) = window.vk_copy(&elements, scale, region, screen)
        {
            **out = result?;
            return Ok(());
        }
        let (renderer, _) = self.workshop(main).context("that screen is gone")?;
        copy(renderer, elements, scale, corner, size, target, clear)
    }

    /// Copy a window by itself, with its menus, wherever it is.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_window(
        &mut self,
        main: &str,
        surface: &WlSurface,
        geometry: Rectangle<i32, Logical>,
        pointer: Option<&Pointer>,
        scale: f64,
        size: (i32, i32),
        mut target: Target,
    ) -> Result<()> {
        let (renderer, scene) = self.workshop(main).context("no screen is on")?;
        let clear = scene.effects.clear;
        let elements = scene.alone(renderer, surface, geometry, pointer, scale);
        let region = Rectangle::from_size(size.into());
        if let Self::Window(window) = self
            && let Target::Pixels(out) = &mut target
            && let Some(result) = window.vk_copy(&elements, scale, region, region.size)
        {
            **out = result?;
            return Ok(());
        }
        let (renderer, _) = self.workshop(main).context("no screen is on")?;
        copy(renderer, elements, scale, (0, 0), size, target, clear)
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        both!(self, d => d.import_dmabuf(buffer))
    }

    /// Draw what changed since the last frame. Returns false, without
    /// touching the display, if nothing did. With `picture`, a copy is put
    /// there: rows from the top, blue first.
    pub fn draw(
        &mut self,
        main: &str,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        match self {
            Self::Window(window) => window.draw(items, scale, picture),
            Self::Screen(screen) => screen.draw(main, items, scale, picture),
        }
    }
}
