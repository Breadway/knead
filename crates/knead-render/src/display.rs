//! Where Knead draws: a window on another desktop, or a real screen.

use anyhow::Result;
use smithay::{
    backend::allocator::{dmabuf::Dmabuf, format::FormatSet},
    input::pointer::CursorIcon,
    output::Mode,
    reexports::wayland_server::protocol::wl_shm,
};

use crate::{
    nested::Nested,
    scene::{Effects, Item},
    screen::Screen,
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

impl Display {
    pub fn mode(&self) -> Mode {
        match self {
            Self::Window(window) => Mode {
                size: window.size(),
                refresh: 60_000,
            },
            Self::Screen(screen) => screen.mode(),
        }
    }

    pub fn scale(&self) -> f64 {
        match self {
            Self::Window(window) => window.scale(),
            Self::Screen(screen) => screen.scale(),
        }
    }

    /// A window's pointer is drawn by the desktop outside.
    pub fn draws_pointer(&self) -> bool {
        matches!(self, Self::Screen(_))
    }

    pub fn screen(&mut self) -> Option<&mut Screen> {
        match self {
            Self::Window(_) => None,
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

    /// Put up a new picture, in rows of red, green, blue and opacity. The
    /// one before stays below it until it is dropped.
    pub fn set_wallpaper(&mut self, pixels: &[u8], size: (i32, i32)) -> Result<()> {
        let texture = both!(self, d => d.import(pixels, size))?;
        both!(self, d => d.scene().0.set_wallpaper(texture));
        Ok(())
    }

    pub fn drop_old_wallpaper(&mut self) {
        both!(self, d => d.scene().0.wallpapers.truncate(1));
    }

    pub fn clear_wallpaper(&mut self) {
        both!(self, d => d.scene().0.wallpapers.clear());
    }

    /// How many times a blur has been made, rather than reused.
    pub fn blurs(&mut self) -> u64 {
        both!(self, d => d.scene().0.blurs())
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

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        both!(self, d => d.import_dmabuf(buffer))
    }

    /// Draw what changed since the last frame. Returns false, without
    /// touching the display, if nothing did. With `picture`, a copy is put
    /// there: rows from the top, blue first.
    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        both!(self, d => d.draw(items, scale, picture))
    }
}
