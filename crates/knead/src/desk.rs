//! Several screens beside each other, each with its own workspaces, bars and
//! wallpaper.
//!
//! Most of Knead works on one screen, the current one, whose parts are in
//! [`Knead`] itself. The others wait here, and [`Knead::on`] trades places
//! with one of them. Positions are measured from the corner of a screen.

use std::time::Instant;

use knead_core::{Direction, Rect, WindowId, World, desk};
use smithay::{
    desktop::{find_popup_root_surface, layer_map_for_output, utils::OutputPresentationFeedback},
    output::Output,
    reexports::wayland_server::{backend::GlobalId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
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
    pub at_bar: bool,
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
            at_bar: false,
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
    /// The last one showed only the lock screen.
    pub covered: bool,
    /// Who wants to know when the last one was seen.
    pub curious: Option<OutputPresentationFeedback>,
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
        swap(&mut self.at_bar, &mut other.at_bar);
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
        if !self.go_to(screen) {
            return None;
        }
        let outermost = self.active.is_none();
        self.active.get_or_insert_with(|| before.clone());
        let made = work(self);
        self.go_to(&before);
        if outermost {
            self.active = None;
            if std::mem::take(&mut self.refocus_later) {
                self.refocus();
            }
            if std::mem::take(&mut self.repoint_later) {
                self.repoint();
            }
        }
        Some(made)
    }

    /// Whether the current screen is the one the user is on, and not only
    /// being looked after by [`Self::on`].
    pub fn is_active(&self) -> bool {
        let here = |active: &String| *active == self.output.name();
        self.active.as_ref().is_none_or(here)
    }

    /// The user went to another screen.
    pub fn switch_to(&mut self, screen: &str) {
        if self.active.is_some() || self.output.name() == screen {
            return;
        }
        self.stop_swiping();
        self.changed();
        if self.go_to(screen) {
            self.changed();
            self.refocus();
        }
    }

    /// Where every screen is, in the order of [`Self::screens`].
    pub fn places(&self) -> Vec<Rect> {
        let others = self.others.iter().map(|m| m.place);
        std::iter::once(self.place).chain(others).collect()
    }

    /// From the corner of this screen to the corner of the desk.
    pub fn corner(&self) -> Point<f64, Logical> {
        (self.place.x, self.place.y).into()
    }

    /// Move the mouse to a point on the desk, onto another screen if it is
    /// there. Returns where that is on the screen it ends up on.
    pub fn travel(&mut self, to: Point<f64, Logical>) -> Point<f64, Logical> {
        let places = self.places();
        let to = knead_core::Point { x: to.x, y: to.y };
        let (screen, at) = desk::cross(&places, 0, to).unwrap_or((0, to));
        if screen == 0 || !self.may_leave() {
            let at = desk::cross(&places[..1], 0, to).map_or(to, |(_, at)| at);
            return Point::from((at.x, at.y)) - self.corner();
        }
        let name = self.screens().swap_remove(screen);
        let carried = self.world.dragging();
        let luggage = carried.and_then(|id| self.world.send_away(id));
        self.switch_to(&name);
        let here = Point::from((at.x, at.y)) - self.corner();
        if let (Some(id), Some(luggage)) = (carried, luggage) {
            self.world.receive(luggage);
            let at = knead_core::Point {
                x: here.x,
                y: here.y,
            };
            self.world.drag_start(id, at);
            self.windows_moved();
        }
        here
    }

    /// Windows are on other screens than before: tell them.
    pub fn windows_moved(&mut self) {
        self.on_each(|state| {
            state.tell_scale();
            state.changed();
        });
        self.refocus();
    }

    /// The nearest screen in a direction.
    pub fn screen_beside(&self, direction: Direction) -> Option<String> {
        let from = self.place.centre();
        let mut best: Option<(f64, String)> = None;
        for m in &self.others {
            let to = m.place.centre();
            let (x, y) = (to.x - from.x, to.y - from.y);
            let (along, across) = match direction {
                Direction::Left => (-x, y.abs()),
                Direction::Right => (x, y.abs()),
                Direction::Up => (-y, x.abs()),
                Direction::Down => (y, x.abs()),
            };
            let far = along + across * 2.0;
            if along > 1.0 && best.as_ref().is_none_or(|(b, _)| far < *b) {
                best = Some((far, m.output.name()));
            }
        }
        best.map(|(_, name)| name)
    }

    /// Go to another screen without the mouse, which is taken along.
    pub fn jump_to(&mut self, screen: &str) {
        self.switch_to(screen);
        let c = self.place.centre();
        self.pointer_at = Point::from((c.x, c.y)) - self.corner();
        self.repoint();
        self.queue_redraw();
    }

    /// Do something on the screen a window, bar or popup is on.
    pub fn on_screen_of<T>(
        &mut self,
        surface: &WlSurface,
        work: impl FnOnce(&mut Self) -> T,
    ) -> Option<T> {
        let popup = self.popups.find_popup(surface);
        let root = popup.and_then(|p| find_popup_root_surface(&p).ok());
        let root = root.unwrap_or_else(|| surface.clone());
        let screen = match self.id_of(&root) {
            Some(id) => self.screen_of(id),
            None => self.screen_of_layer(&root),
        };
        let screen = screen.unwrap_or_else(|| self.output.name());
        self.on(&screen, work)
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
