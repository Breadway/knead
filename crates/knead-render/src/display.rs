//! Where Knead draws: a window on another desktop, a real screen, or nowhere
//! that can be seen.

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
    hidden::{Hidden, Shared},
    nested::Nested,
    scene::{Effects, Item, Pointer, SceneBuilder},
    screen::Screen,
    shaders::Rows,
};

pub enum Display {
    Window(Box<Nested>),
    Screen(Box<Screen>),
    Hidden(Box<Hidden>),
}

macro_rules! each {
    ($self:ident, $inner:ident => $does:expr) => {
        match $self {
            Self::Window($inner) => $does,
            Self::Screen($inner) => $does,
            Self::Hidden($inner) => $does,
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
            Self::Hidden(hidden) => Mode {
                size: hidden.size(),
                refresh: 60_000,
            },
        }
    }

    pub fn scale(&self, main: &str) -> f64 {
        match self {
            Self::Window(window) => window.scale(),
            Self::Screen(screen) => screen.scale(main),
            Self::Hidden(hidden) => hidden.scale(),
        }
    }

    /// A window's pointer is drawn by the desktop outside.
    pub fn draws_pointer(&self) -> bool {
        matches!(self, Self::Screen(_) | Self::Hidden(_))
    }

    /// Whether HDR10 is on for a screen, or for any screen.
    pub fn hdr_on(&self, name: &str) -> bool {
        match self {
            Self::Window(_) | Self::Hidden(_) => false,
            Self::Screen(screen) => screen.hdr_on(name),
        }
    }

    pub fn any_hdr(&self) -> bool {
        match self {
            Self::Window(_) | Self::Hidden(_) => false,
            Self::Screen(screen) => screen.any_hdr(),
        }
    }

    /// The HDR limits of a screen that is showing HDR now.
    pub fn hdr_display_of(&self, name: &str) -> Option<crate::colour::HdrDisplay> {
        match self {
            Self::Window(_) | Self::Hidden(_) => None,
            Self::Screen(screen) => screen.hdr_display_of(name),
        }
    }

    /// The HDR limits of the first screen showing HDR now.
    pub fn hdr_display(&self) -> Option<crate::colour::HdrDisplay> {
        match self {
            Self::Window(_) | Self::Hidden(_) => None,
            Self::Screen(screen) => screen.hdr_display(),
        }
    }

    pub fn screen(&mut self) -> Option<&mut Screen> {
        match self {
            Self::Window(_) | Self::Hidden(_) => None,
            Self::Screen(screen) => Some(screen),
        }
    }

    fn scene(&mut self, main: &str) -> Option<&mut SceneBuilder> {
        match self {
            Self::Window(window) => window.scenes().next().map(|(_, scene)| scene),
            Self::Hidden(hidden) => hidden.scenes().next().map(|(_, scene)| scene),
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
        each!(self, d => d.set_effects(effects));
    }

    /// Put up a new picture, in rows of red, green, blue and opacity. The
    /// one before stays below it until it is dropped.
    pub fn set_wallpaper(&mut self, main: &str, pixels: &[u8], size: (i32, i32)) -> Result<()> {
        let texture = each!(self, d => d.import(pixels, size))?;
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
        each!(self, d => d.scenes().map(|(_, scene)| scene.blurs()).sum())
    }

    /// Average and worst GPU milliseconds per frame since the last call.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        each!(self, d => d.take_gpu_times())
    }

    pub fn shm_formats(&mut self) -> Vec<wl_shm::Format> {
        each!(self, d => d.shm_formats())
    }

    /// The formats apps can share without copying, and the GPU to use.
    pub fn dmabuf_formats(&mut self) -> (FormatSet, Option<u64>) {
        each!(self, d => d.dmabuf_formats())
    }

    fn workshop(&mut self, main: &str) -> Option<(&mut GlesRenderer, &mut SceneBuilder)> {
        match self {
            Self::Window(window) => Some(window.workshop()),
            Self::Screen(screen) => screen.workshop(main),
            Self::Hidden(hidden) => Some(hidden.workshop()),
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
        target: Target,
    ) -> Result<()> {
        let screen = self.mode(main).size;
        let (renderer, scene) = self.workshop(main).context("that screen is gone")?;
        let wanted = |i: &&Item| pointer || !matches!(i, Item::Pointer(_));
        let items: Vec<Item> = items.iter().filter(wanted).cloned().collect();
        let clear = scene.effects.clear;
        let elements = scene.build(
            renderer,
            &items,
            scale,
            screen,
            Rows { sign: 1, offset: 0 },
            false,
        );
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
        target: Target,
    ) -> Result<()> {
        let (renderer, scene) = self.workshop(main).context("no screen is on")?;
        let clear = scene.effects.clear;
        let elements = scene.alone(renderer, surface, geometry, pointer, scale);
        copy(renderer, elements, scale, (0, 0), size, target, clear)
    }

    /// A frame of a desktop that no screen shows, for another thread.
    pub fn frame(&mut self, items: &[Item], scale: f64) -> Result<Option<Shared>> {
        match self {
            Self::Hidden(hidden) => hidden.frame(items, scale),
            _ => Ok(None),
        }
    }

    pub fn drop_frames(&mut self) {
        if let Self::Hidden(hidden) = self {
            hidden.drop_frames();
        }
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        each!(self, d => d.import_dmabuf(buffer))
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
            Self::Hidden(hidden) => hidden.draw(items, scale, picture),
        }
    }
}
