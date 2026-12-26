//! Several screens beside each other, each with its own workspaces, bars and
//! wallpaper.
//!
//! Most of Knead works on one screen, the current one, whose parts are in
//! [`Knead`] itself. The others wait here, and [`Knead::on`] trades places
//! with one of them. Positions are measured from the corner of a screen.

use std::time::Instant;

use knead_core::{Rect, WindowId, World};
use smithay::{
    desktop::layer_map_for_output,
    output::Output,
    reexports::wayland_server::{backend::GlobalId, protocol::wl_surface::WlSurface},
    wayland::session_lock::LockSurface,
};

use crate::{layers::Layers, state::Knead, wallpaper::Wall};

/// Everything that belongs to one screen.
pub struct Monitor {
    pub output: Output,
    pub global: GlobalId,
    pub world: World,
    pub layers: Layers,
    pub wall: Wall,
    pub lock_surface: Option<LockSurface>,
    pub preview_of: Option<(usize, Rect)>,
    pub at_top: bool,
    /// Where it is on the desk.
    pub place: Rect,
    pub frames: Frames,
}

impl Monitor {
    pub fn new(output: Output, global: GlobalId, world: World) -> Self {
        Self {
            output,
            global,
            world,
            layers: Layers::default(),
            wall: Wall::default(),
            lock_surface: None,
            preview_of: None,
            at_top: false,
            place: Rect::new(0.0, 0.0, 1.0, 1.0),
            frames: Frames {
                layout_dirty: true,
                ..Frames::default()
            },
        }
    }
}

/// What is known about a screen's next frame.
#[derive(Default)]
pub struct Frames {
    pub queued: bool,
    pub layout_dirty: bool,
    pub last: Option<Instant>,
    pub timer: bool,
}

impl Knead {
    fn trade(&mut self, other: &mut Monitor) {
        use std::mem::swap;
        swap(&mut self.output, &mut other.output);
        swap(&mut self.global, &mut other.global);
        swap(&mut self.world, &mut other.world);
        swap(&mut self.layers, &mut other.layers);
        swap(&mut self.wall, &mut other.wall);
        swap(&mut self.lock.surface, &mut other.lock_surface);
        swap(&mut self.preview_of, &mut other.preview_of);
        swap(&mut self.at_top, &mut other.at_top);
        swap(&mut self.place, &mut other.place);
        swap(&mut self.frames, &mut other.frames);
    }

    /// Do something on another screen, then come back. Nothing happens if
    /// that screen is gone.
    pub fn on<T>(&mut self, screen: &str, work: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let before = self.output.name();
        if before == screen {
            return Some(work(self));
        }
        self.go_to(screen).then(|| {
            let made = work(self);
            self.go_to(&before);
            made
        })
    }

    /// Make a screen the current one. Returns false if it is gone.
    pub fn go_to(&mut self, screen: &str) -> bool {
        if self.output.name() == screen {
            return true;
        }
        let Some(at) = self.others.iter().position(|m| m.output.name() == screen) else {
            return false;
        };
        let mut other = self.others.swap_remove(at);
        self.trade(&mut other);
        self.others.push(other);
        true
    }

    /// The names of all screens, the current one first.
    pub fn screens(&self) -> Vec<String> {
        let others = self.others.iter().map(|m| m.output.name());
        std::iter::once(self.output.name()).chain(others).collect()
    }

    pub fn on_each(&mut self, mut work: impl FnMut(&mut Self)) {
        for screen in self.screens() {
            self.on(&screen, &mut work);
        }
    }

    /// The screen a window is on.
    pub fn screen_of(&self, id: WindowId) -> Option<String> {
        if self.world.contains(id) {
            return Some(self.output.name());
        }
        let on = self.others.iter().find(|m| m.world.contains(id))?;
        Some(on.output.name())
    }

    /// The screen a bar, panel or lock screen is on.
    pub fn screen_of_layer(&self, root: &WlSurface) -> Option<String> {
        use smithay::desktop::WindowSurfaceType;
        let has = |output: &Output, lock: Option<&LockSurface>| {
            let map = layer_map_for_output(output);
            map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)
                .is_some()
                || lock.is_some_and(|l| l.wl_surface() == root)
        };
        if has(&self.output, self.lock.surface.as_ref()) {
            return Some(self.output.name());
        }
        let mut others = self.others.iter();
        let on = others.find(|m| has(&m.output, m.lock_surface.as_ref()))?;
        Some(on.output.name())
    }
}
