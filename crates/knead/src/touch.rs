//! Fingers on a touchscreen. Apps get them, apart from three at once, those
//! that come in from the side, and those on something that is ours.

use std::time::Duration;

use knead_core::{Rect, WindowId, tree::Side};
use smithay::{
    backend::input::{ButtonState, InputBackend, InputTime, TouchEvent, TouchSlot},
    desktop::{PopupGrab, PopupUngrabStrategy},
    input::touch::{DownEvent, MotionEvent, UpEvent},
    reexports::{
        calloop::{RegistrationToken, timer::TimeoutAction},
        wayland_server::Resource,
    },
    utils::{Logical, Point, SERIAL_COUNTER, Size},
    wayland::{seat::WaylandFocus, shell::wlr_layer::Layer},
};

use crate::{
    input::{LEFT, Mouse, Swipe},
    state::{Hit, Knead},
};

/// How close to the side of the screen a finger has to come in.
const EDGE: f64 = 10.0;
/// How far it then goes before a panel opens.
const PULL: f64 = 36.0;
/// How far a finger can move by accident.
const STILL: f64 = 12.0;
/// How near to a window its edge can be taken, in the gap around it.
const NEAR: f64 = 16.0;
/// How far three fingers go before it is clear what they are doing.
const DECIDE: f64 = 24.0;
/// Three fingers that stay this long pick up a window.
const HOLD: Duration = Duration::from_millis(450);

type At = Point<f64, Logical>;

struct Finger {
    slot: TouchSlot,
    /// On the desk, as [`Knead::corner`] counts.
    at: At,
    /// Where it came down.
    from: At,
}

/// What the fingers that are down are for, until all of them are gone.
#[derive(Clone, Copy, Default, PartialEq)]
enum Use {
    #[default]
    Nothing,
    Apps,
    /// It came in at the side, and may be on its way to open a panel.
    Edge(At),
    /// It does what the mouse would do, with its button held or without.
    Mouse(bool),
    /// Three or more: workspaces and the overview.
    Swipe,
    /// It has done what it was for.
    Spent,
}

#[derive(Default)]
pub struct Touch {
    fingers: Vec<Finger>,
    using: Use,
    /// The middle and the width of three fingers when last looked at.
    seen: (At, f64),
    hold: Option<RegistrationToken>,
    /// Touch was used last, and not the mouse.
    pub last: bool,
    /// The screen that is touched, if its device knows.
    pub screen: Option<String>,
    /// The menu that is open.
    pub menu: Option<PopupGrab<Knead>>,
}

impl Touch {
    /// The middle of all fingers, and how far they are from it.
    fn middle(&self) -> (At, f64) {
        let n = self.fingers.len().max(1) as f64;
        let sum = |of: fn(&Finger) -> f64| self.fingers.iter().map(of).sum::<f64>() / n;
        let middle = Point::from((sum(|f| f.at.x), sum(|f| f.at.y)));
        let far = |f: &Finger| (f.at - middle).x.hypot((f.at - middle).y);
        (middle, self.fingers.iter().map(far).sum::<f64>() / n)
    }
}

impl Knead {
    /// A finger or a pen was used last, and not the mouse.
    pub fn by_hand(&self) -> bool {
        self.touch.last || self.pen.near
    }

    /// Where on the desk an event is. A touchscreen belongs to one screen.
    pub fn touched_at<B: InputBackend>(
        &mut self,
        event: &impl smithay::backend::input::AbsolutePositionEvent<B>,
    ) -> At {
        let on = |(w, h): (u16, u16)| {
            let at = event.position_transformed((i32::from(w), i32::from(h)).into());
            (at.x, at.y)
        };
        let name = self.touch.screen.as_deref();
        let Some((main, (x, y))) = self.gfx.screen().and_then(|s| s.touched(name, on)) else {
            // In a window.
            let size = Size::<f64, Logical>::from((self.place.w, self.place.h));
            return event.position_transformed(size.to_i32_round());
        };
        let other = self.others.iter().find(|m| m.output.name() == main);
        let place = other.map_or(self.place, |m| m.place);
        (place.x + x, place.y + y).into()
    }

    pub fn finger_down<B: InputBackend>(
        &mut self,
        event: &(impl TouchEvent<B> + smithay::backend::input::AbsolutePositionEvent<B>),
    ) {
        if self.seat.get_touch().is_none() {
            self.seat.add_touch();
        }
        let (slot, at, time) = (event.slot(), self.touched_at(event), event.time());
        self.touch.last = true;
        self.queue_redraw();
        if self.touch.fingers.is_empty() {
            self.touch.using = Use::Nothing;
            let places = self.places();
            let there = knead_core::Point { x: at.x, y: at.y };
            let screen = places.iter().position(|r| r.contains(there));
            if let Some(screen) = screen.filter(|n| *n > 0) {
                let name = self.screens().swap_remove(screen);
                self.switch_to(&name);
            }
        }
        if self.keys_down(Some(slot), at - self.corner(), time) {
            return;
        }
        self.touch.fingers.push(Finger { slot, at, from: at });
        let count = self.touch.fingers.len();
        if self.locked() {
            self.touch.using = Use::Apps;
            return self.give_finger(slot, at, time);
        }
        match self.touch.using {
            Use::Nothing => {
                // The bar may be there, but it is not dragged.
                if self.edge_at(at).is_some() {
                    self.touch.using = Use::Edge(at);
                } else {
                    self.finger_lands(slot, at, time);
                }
            }
            Use::Apps | Use::Edge(_) if count >= 3 && self.carrying.is_none() => {
                self.take_back(InputTime::now());
                self.touch.using = Use::Swipe;
                self.held.gesture = Some(Swipe::Unsure(0.0, 0.0));
                self.touch.seen = self.touch.middle();
                self.touch.hold = self.timer(HOLD, |state| {
                    state.touch.hold = None;
                    state.pick_up();
                    TimeoutAction::Drop
                });
            }
            Use::Edge(from) => {
                self.edge_was_a_touch(from, time);
                if self.touch.using == Use::Apps {
                    self.give_finger(slot, at, time);
                }
            }
            Use::Apps => self.give_finger(slot, at, time),
            _ => {}
        }
    }

    fn stop_hold(&mut self) {
        if let Some(token) = self.touch.hold.take() {
            self.handle.remove(token);
        }
    }

    /// The first finger, on whatever is there.
    fn finger_lands(&mut self, slot: TouchSlot, at: At, time: InputTime) {
        let here = at - self.corner();
        let hit = self.under(here);
        self.leave_menu(hit.as_ref());
        let bar = self.world.look.bar_depth() + NEAR;
        let point = knead_core::Point {
            x: here.x,
            y: here.y,
        };
        if self.at_bar && self.world.from_bar_edge(point) > bar {
            self.at_bar = false;
            self.queue_redraw();
        }
        if matches!(hit, Some(Hit::Tab(_) | Hit::Picture(_) | Hit::Workspace(_))) {
            self.touch.using = Use::Mouse(true);
            self.pointer(here, time);
            return self.button(LEFT, ButtonState::Pressed, time);
        }
        if let Some(id) = self.edge_near(here) {
            self.touch.using = Use::Mouse(false);
            self.pointer(here, time);
            return self.grab_edge(id, true);
        }
        self.press_on(hit.as_ref());
        self.held.pressed_at = Some(here);
        self.touch.using = Use::Apps;
        self.give_finger(slot, at, time);
    }

    /// What is pressed gets the keyboard.
    pub fn press_on(&mut self, hit: Option<&Hit>) {
        self.click_layer(match hit {
            Some(Hit::Layer(surface, _)) => Some(surface),
            _ => None,
        });
        if let Some(Hit::Window(id, _)) = hit
            && self.world.focused() != Some(*id)
            && self.world.takes_focus(*id)
        {
            self.world.focus(*id);
            self.changed();
            self.refocus();
        }
    }

    fn give_finger(&mut self, slot: TouchSlot, at: At, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        let target = self.target_of(self.under(at - self.corner()));
        let event = DownEvent {
            slot,
            location: at,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        touch.down(self, target, &event);
    }

    /// Tell the app that what it was given so far was not for it.
    fn take_back(&mut self, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        // Smithay leaves out fingers that did nothing since the last frame.
        let fingers = self.touch.fingers.iter().map(|f| (f.slot, f.at));
        for (slot, location) in fingers.collect::<Vec<_>>() {
            let still = MotionEvent {
                slot,
                location,
                time,
            };
            touch.motion(self, None, &still);
        }
        touch.cancel(self);
        self.carrying = None;
    }

    /// A window whose edge is right beside this, where no app is.
    fn edge_near(&self, here: At) -> Option<WindowId> {
        let above = [Layer::Overlay, Layer::Top];
        if self.world.zoomed()
            || self.world.is_covered()
            || self.layer_under(here, &above).is_some()
        {
            return None;
        }
        let point = knead_core::Point {
            x: here.x,
            y: here.y,
        };
        let shown: Vec<_> = self.world.visible();
        if shown.iter().any(|p| p.rect.contains(point)) {
            return None;
        }
        let far = |r: Rect| {
            let x = (r.x - point.x).max(point.x - r.x - r.w).max(0.0);
            let y = (r.y - point.y).max(point.y - r.y - r.h).max(0.0);
            x.hypot(y)
        };
        let near = shown.iter().filter(|p| !p.picture && far(p.rect) < NEAR);
        near.min_by(|a, b| far(a.rect).total_cmp(&far(b.rect)))
            .map(|p| p.id)
    }

    /// It did not go on to open a panel, so what is there should have it.
    fn edge_was_a_touch(&mut self, from: At, time: InputTime) {
        let Some(slot) = self.touch.fingers.first().map(|f| f.slot) else {
            return;
        };
        self.finger_lands(slot, from, time);
    }

    pub fn finger_moves(&mut self, slot: TouchSlot, at: At, time: InputTime) {
        let before = self.touch.middle().0;
        let Some(finger) = self.touch.fingers.iter_mut().find(|f| f.slot == slot) else {
            return;
        };
        finger.at = at;
        if let Use::Edge(from) = self.touch.using {
            let moved = at - from;
            let side = self.edge_at(from).unwrap_or(Side::Left);
            let (inward, along) = match side {
                Side::Left => (moved.x, moved.y.abs()),
                Side::Right => (-moved.x, moved.y.abs()),
                Side::Bottom => (-moved.y, moved.x.abs()),
                Side::Top => (moved.y, moved.x.abs()),
            };
            if inward > PULL && inward > along {
                self.touch.using = Use::Spent;
                return self.pulled_in(side);
            }
            // Along the edge, as one scrolls.
            if along <= STILL || along < inward {
                return;
            }
            self.edge_was_a_touch(from, time);
        }
        let step = self.touch.middle().0 - before;
        match self.touch.using {
            Use::Apps => {
                let here = at - self.corner();
                if self.carrying.is_some() {
                    self.pointer_at = here;
                    self.queue_redraw();
                }
                let target = self.target_of(self.under(here));
                if let Some(touch) = self.seat.get_touch() {
                    let event = MotionEvent {
                        slot,
                        location: at,
                        time,
                    };
                    touch.motion(self, target, &event);
                }
            }
            Use::Mouse(_) => self.pointer(self.pointer_at + step, time),
            _ => {}
        }
    }

    pub fn finger_up(&mut self, slot: TouchSlot, time: InputTime) {
        if self.keys_up(Some(slot), time) {
            return;
        }
        if let Use::Edge(from) = self.touch.using {
            self.edge_was_a_touch(from, time);
        }
        let tapped = |f: &Finger| (f.at - f.from).x.hypot((f.at - f.from).y) < STILL;
        let tap = self.touch.fingers.len() == 1 && self.touch.fingers.iter().all(tapped);
        self.touch.fingers.retain(|f| f.slot != slot);
        let left = self.touch.fingers.len();
        match self.touch.using {
            Use::Apps => {
                if let Some(touch) = self.seat.get_touch() {
                    let serial = SERIAL_COUNTER.next_serial();
                    touch.up(self, &UpEvent { slot, serial, time });
                }
                // The field may have been the one in use already.
                if tap {
                    self.text_changed(true);
                }
            }
            Use::Mouse(true) if left == 0 => self.button(LEFT, ButtonState::Released, time),
            Use::Mouse(false) if left == 0 => self.let_go(),
            Use::Swipe if left < 3 => {
                self.touch.using = Use::Spent;
                self.stop_hold();
                self.stop_swiping();
            }
            _ => {}
        }
        if left == 0 {
            self.touch.using = Use::Nothing;
        }
    }

    pub fn fingers_told(&mut self) {
        if self.touch.using == Use::Swipe {
            return self.swiped();
        }
        if self.touch.using == Use::Apps
            && let Some(touch) = self.seat.get_touch()
        {
            touch.frame(self);
        }
    }

    /// Three fingers moved. They never do so at quite the same time, so one
    /// alone says little.
    fn swiped(&mut self) {
        let Some(swipe) = &mut self.held.gesture else {
            return;
        };
        let (middle, wide) = self.touch.middle();
        let (step, wider) = (middle - self.touch.seen.0, wide - self.touch.seen.1);
        let (dx, up) = if matches!(swipe, Swipe::Unsure(..)) {
            let along = step.x.hypot(step.y);
            if along.max(wider.abs()) < DECIDE {
                return;
            }
            // Closer together does the same as going up.
            match wider.abs() > along {
                true => swipe.moved(0.0, wider * 1.5),
                false => swipe.moved(step.x, step.y),
            }
        } else {
            swipe.moved(step.x, step.y + wider * 1.5)
        };
        self.touch.seen = (middle, wide);
        self.stop_hold();
        if dx != 0.0 {
            self.world.swipe_by(-dx);
        } else if up != 0.0 {
            self.world.reveal_by(up * 3.0 / self.screen_size().h);
        }
        self.changed();
    }

    /// The device gave up, for example since a palm is on it.
    pub fn fingers_gone(&mut self) {
        self.stop_hold();
        self.release_keys();
        let using = std::mem::take(&mut self.touch.using);
        if using == Use::Apps {
            self.take_back(InputTime::now());
        }
        self.touch.fingers.clear();
        match using {
            Use::Mouse(true) => self.button(LEFT, ButtonState::Released, InputTime::now()),
            Use::Mouse(false) => self.let_go(),
            Use::Swipe => self.stop_swiping(),
            _ => {}
        }
    }

    /// The side of the screen this is at. The top one is the bar's.
    fn edge_at(&self, at: At) -> Option<Side> {
        let (at, size) = (at - self.corner(), self.screen_size());
        match () {
            () if at.x < EDGE => Some(Side::Left),
            () if at.x > size.w - EDGE => Some(Side::Right),
            () if at.y > size.h - EDGE => Some(Side::Bottom),
            () => None,
        }
    }

    /// A finger came in from a side.
    fn pulled_in(&mut self, side: Side) {
        if self.world.look.bar_autohide && self.world.look.bar_side == side {
            self.at_bar = true;
            return self.queue_redraw();
        }
        let open = match side {
            Side::Left => "find",
            Side::Right => "control",
            _ => return self.show_keys(true),
        };
        self.broadcast("panel", &serde_json::json!({ "open": open }));
    }

    /// Three fingers have stayed on a window.
    fn pick_up(&mut self) {
        if self.touch.using != Use::Swipe || !matches!(self.held.gesture, Some(Swipe::Unsure(..))) {
            return;
        }
        let here = self.touch.middle().0 - self.corner();
        if let Some(Hit::Window(id, _)) = self.under(here) {
            self.held.gesture = None;
            self.touch.using = Use::Mouse(false);
            self.pointer_at = here;
            self.take_mouse(id, Mouse::Drag);
        }
    }

    /// An app wants the window it is touched in to be moved or resized.
    pub fn finger_takes(&mut self, id: WindowId, mouse: impl FnOnce(WindowId) -> Mouse) {
        if self.touch.using != Use::Apps {
            return;
        }
        self.take_back(InputTime::now());
        self.touch.using = Use::Mouse(false);
        self.pointer_at = self.touch.middle().0 - self.corner();
        self.take_mouse(id, mouse(id));
    }

    /// A touch beside an open menu closes it.
    pub fn leave_menu(&mut self, hit: Option<&Hit>) {
        let Some(mut menu) = self.touch.menu.take().filter(|m| !m.has_ended()) else {
            return;
        };
        let touched = match hit {
            Some(Hit::Window(_, Some((surface, _))) | Hit::Layer(surface, _)) => Some(surface),
            _ => None,
        };
        let open = menu.current_grab();
        let open = open.as_ref().and_then(WaylandFocus::wl_surface);
        let same = touched.zip(open.as_deref());
        if same.is_some_and(|(a, b)| a.id().same_client_as(&b.id())) {
            self.touch.menu = Some(menu);
            return;
        }
        let _ = menu.ungrab(PopupUngrabStrategy::All);
        self.repoint();
        self.refocus();
    }
}
