//! Where Knead draws: a window on another desktop, or a real screen.

use anyhow::{Context, Result};
use smithay::{
    backend::allocator::{Fourcc, dmabuf::Dmabuf, format::FormatSet},
    input::pointer::CursorIcon,
    output::Mode,
    reexports::wayland_server::protocol::{wl_shm, wl_surface::WlSurface},
    utils::{Logical, Physical, Rectangle, Size},
};

use crate::{
    copy::{Target, copy},
    gfx::Gfx,
    hidden::{Hidden, Shared},
    nested::{Job, Nested},
    scene::{Effects, Item, Pointer, SceneBuilder},
    screen::Screen,
    shaders::Rows,
};

pub enum Display {
    Window(Box<Nested>),
    Screen(Box<Screen>),
    Hidden(Box<Hidden>),
}

macro_rules! both {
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

    pub fn set_cursor(&self, icon: Option<CursorIcon>) {
        if let Self::Window(window) = self {
            window.set_cursor(icon);
        }
    }

    pub fn set_effects(&mut self, effects: Effects) {
        both!(self, d => d.set_effects(effects));
    }

    /// Do something with the renderer and the scene of one picture.
    fn work<T>(&mut self, main: &str, job: impl Job<T>) -> Option<T> {
        match self {
            Self::Window(window) => Some(window.work(job)),
            Self::Screen(screen) => {
                let (renderer, scene) = screen.workshop(main)?;
                Some(job.run(renderer, scene))
            }
            Self::Hidden(hidden) => Some(hidden.work(job)),
        }
    }

    /// Put up a new picture, in rows of red, green, blue and opacity. The
    /// one before stays below it until it is dropped.
    pub fn set_wallpaper(&mut self, main: &str, pixels: &[u8], size: (i32, i32)) -> Result<()> {
        self.work(main, Hang { pixels, size }).unwrap_or(Ok(()))
    }

    pub fn drop_old_wallpaper(&mut self, main: &str) {
        self.work(main, Keep(1));
    }

    pub fn clear_wallpaper(&mut self, main: &str) {
        self.work(main, Keep(0));
    }

    /// How many times a blur has been made, rather than reused.
    pub fn blurs(&mut self) -> u64 {
        match self {
            Self::Window(window) => window.blurs(),
            Self::Screen(screen) => screen.scenes().map(|(_, scene)| scene.blurs()).sum(),
            Self::Hidden(hidden) => hidden.blurs(),
        }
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
        let job = CopyScreen {
            items,
            scale,
            screen: self.mode(main).size,
            pointer,
            corner,
            size,
            target,
        };
        self.work(main, job).context("that screen is gone")?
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
        let job = CopyWindow {
            surface,
            geometry,
            pointer,
            scale,
            size,
            target,
        };
        self.work(main, job).context("no screen is on")?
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
            Self::Hidden(hidden) => hidden.draw(items, scale, picture),
        }
    }
}

struct Hang<'a> {
    pixels: &'a [u8],
    size: (i32, i32),
}

impl Job<Result<()>> for Hang<'_> {
    fn run<R: Gfx>(self, renderer: &mut R, scene: &mut SceneBuilder<R>) -> Result<()> {
        let size = self.size.into();
        let texture = renderer.import_memory(self.pixels, Fourcc::Abgr8888, size, false)?;
        scene.set_wallpaper(texture);
        Ok(())
    }
}

/// How many wallpapers to keep.
struct Keep(usize);

impl Job<()> for Keep {
    fn run<R: Gfx>(self, _: &mut R, scene: &mut SceneBuilder<R>) {
        scene.wallpapers.truncate(self.0);
    }
}

struct CopyScreen<'a, 'b> {
    items: &'a [Item],
    scale: f64,
    screen: Size<i32, Physical>,
    pointer: bool,
    corner: (i32, i32),
    size: (i32, i32),
    target: Target<'b>,
}

impl Job<Result<()>> for CopyScreen<'_, '_> {
    fn run<R: Gfx>(self, renderer: &mut R, scene: &mut SceneBuilder<R>) -> Result<()> {
        let wanted = |i: &&Item| self.pointer || !matches!(i, Item::Pointer(_));
        let items: Vec<Item> = self.items.iter().filter(wanted).cloned().collect();
        let (clear, scale) = (scene.effects.clear, self.scale);
        let rows = Rows { sign: 1, offset: 0 };
        let elements = scene.build(renderer, &items, scale, self.screen, rows, false);
        let (corner, size) = (self.corner, self.size);
        copy(renderer, elements, scale, corner, size, self.target, clear)
    }
}

struct CopyWindow<'a, 'b> {
    surface: &'a WlSurface,
    geometry: Rectangle<i32, Logical>,
    pointer: Option<&'a Pointer>,
    scale: f64,
    size: (i32, i32),
    target: Target<'b>,
}

impl Job<Result<()>> for CopyWindow<'_, '_> {
    fn run<R: Gfx>(self, renderer: &mut R, scene: &mut SceneBuilder<R>) -> Result<()> {
        let (clear, scale) = (scene.effects.clear, self.scale);
        let elements = scene.alone(renderer, self.surface, self.geometry, self.pointer, scale);
        copy(
            renderer,
            elements,
            scale,
            (0, 0),
            self.size,
            self.target,
            clear,
        )
    }
}
