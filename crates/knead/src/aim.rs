//! Lets a game hold the mouse still and read how it moves, for looking around.

use smithay::{
    backend::input::{InputBackend, InputTime, PointerMotionEvent},
    input::pointer::{PointerHandle, RelativeMotionEvent},
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
    wayland::{
        compositor::get_parent,
        pointer_constraints::{
            ConstraintRemove, PointerConstraint, PointerConstraintsHandler,
            PointerConstraintsState, with_pointer_constraint,
        },
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
    },
};

use crate::state::Knead;

pub struct Aim {
    _constraints: PointerConstraintsState,
    _relative: RelativePointerManagerState,
    /// Where the app says the mouse should be once it lets go.
    hint: Option<Point<f64, Logical>>,
}

impl Aim {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _constraints: PointerConstraintsState::new::<Knead>(display),
            _relative: RelativePointerManagerState::new::<Knead>(display),
            hint: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hold {
    Locked,
    /// It moves, but only inside the window.
    Confined,
}

fn root(surface: &WlSurface) -> WlSurface {
    let mut surface = surface.clone();
    while let Some(parent) = get_parent(&surface) {
        surface = parent;
    }
    surface
}

impl Knead {
    /// The mouse belongs to an app only while the keyboard does too, so that
    /// a panel or another window can always be used.
    fn may_hold(&self, surface: &WlSurface) -> bool {
        let keyboard = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let typing = keyboard.as_ref().and_then(WaylandFocus::wl_surface);
        self.held.mouse.is_none()
            && !self.locked()
            && !self.world.zoomed()
            && typing.is_some_and(|s| root(&s) == root(surface))
    }

    /// How an app holds the mouse now. Lets go if it no longer may.
    fn hold(&self, pointer: &PointerHandle<Self>) -> Option<Hold> {
        let surface = pointer.current_focus()?.surface;
        let allowed = self.may_hold(&surface);
        with_pointer_constraint(&surface, pointer, |constraint| {
            let constraint = constraint.filter(|c| c.is_active())?;
            if !allowed {
                constraint.deactivate();
                return None;
            }
            Some(match &*constraint {
                PointerConstraint::Locked(_) => Hold::Locked,
                PointerConstraint::Confined(_) => Hold::Confined,
            })
        })
    }

    /// Give the mouse to the app under it, if that has asked for it.
    pub fn give_mouse(&self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        if !self.may_hold(&focus.surface) {
            return;
        }
        let under = self.target_of(self.under(self.pointer_at));
        let Some((_, corner)) = under.filter(|(u, _)| u.surface == focus.surface) else {
            return;
        };
        let at = (self.pointer_at + self.corner() - corner).to_i32_round();
        with_pointer_constraint(&focus.surface, &pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && constraint.region().is_none_or(|r| r.contains(at))
            {
                constraint.activate();
            }
        });
    }

    /// A mouse or touchpad moved, by some distance rather than to a place.
    pub fn mouse_moved<B: InputBackend>(&mut self, event: &impl PointerMotionEvent<B>) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let hold = self.hold(&pointer);
        let target = self.target_of(self.under(self.pointer_at));
        let time: InputTime = event.time();
        pointer.relative_motion(
            self,
            target,
            &RelativeMotionEvent {
                delta: event.delta(),
                delta_unaccel: event.delta_unaccel(),
                time,
            },
        );
        if hold == Some(Hold::Locked) {
            return pointer.frame(self);
        }
        let to = self.corner() + self.pointer_at + event.delta();
        if hold == Some(Hold::Confined) {
            let here = to - self.corner();
            let there = self.target_of(self.under(here)).map(|(u, _)| u.surface);
            if there != pointer.current_focus().map(|u| u.surface) {
                return pointer.frame(self);
            }
        }
        let at = self.travel(to);
        self.pointer(at, time);
    }
}

impl PointerConstraintsHandler for Knead {
    fn new_constraint(&mut self, _: &WlSurface, _: &PointerHandle<Self>) {
        self.give_mouse();
    }

    fn remove_constraint(&mut self, _: &WlSurface, _: &PointerHandle<Self>, why: ConstraintRemove) {
        let hint = self.aim.hint.take();
        if let (ConstraintRemove::Destroyed(PointerConstraint::Locked(_)), Some(at)) = (why, hint) {
            // Not now: what holds the mouse is still being changed.
            self.handle.insert_idle(move |state| {
                let at = state.travel(state.corner() + at);
                state.pointer(at, InputTime::now());
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let under = self.target_of(self.under(self.pointer_at));
        if let Some((_, corner)) = under.filter(|(u, _)| u.surface == *surface) {
            self.aim.hint = Some(corner - self.corner() + location);
        }
    }
}
