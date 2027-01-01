//! The user goes into a desktop made for an agent, on the whole screen. Knead
//! shows its frames from the memory of the GPU and passes on the mouse and
//! keyboard. The agent waits meanwhile.

use std::time::Duration;

use knead_core::config::Mods;
use knead_ipc::Hold;
use knead_render::{Align, Item, Label, Mirror, Panel, Shared};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, ButtonState, InputBackend, InputEvent, InputTime, KeyState,
        PointerButtonEvent, PointerMotionEvent, TouchEvent, TouchSlot,
    },
    input::{
        keyboard::{Keycode, xkb},
        pointer::AxisFrame,
    },
    reexports::calloop::timer::TimeoutAction,
    utils::{Logical, Point, Rectangle, Size},
};
use tracing::warn;

use crate::{agents::Order, input::LEFT, state::Knead};

/// How long it says how to get out.
const HINT: Duration = Duration::from_secs(4);
/// When every picture is still in use.
const AGAIN: Duration = Duration::from_millis(8);

pub struct Visit {
    pub name: String,
    /// The user's screen it is on.
    screen: String,
    size: (i32, i32),
    frame: Option<Shared>,
    turn: u64,
    hint: bool,
    fingers: Vec<TouchSlot>,
}

/// What the user does there.
pub enum Deed {
    /// In pixels of the desktop.
    Move(f64, f64),
    Button(u32, ButtonState),
    Wheel(AxisFrame),
    Key(Keycode, KeyState),
}

/// Where a desktop of this many pixels goes on a screen, and how large one of
/// its pixels is there.
fn fit((w, h): (i32, i32), screen: Size<f64, Logical>) -> (Rectangle<f64, Logical>, f64) {
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let part = (screen.w / w).min(screen.h / h);
    let size = Size::from((w * part, h * part));
    let at = ((screen.w - size.w) / 2.0, (screen.h - size.h) / 2.0);
    (Rectangle::new(at.into(), size), part)
}

/// A place on the screen in pixels of the desktop, or the nearest one there is.
fn inside(at: Point<f64, Logical>, (w, h): (i32, i32), screen: Size<f64, Logical>) -> (f64, f64) {
    let (area, part) = fit((w, h), screen);
    let on = |at: f64, most: i32| (at / part).clamp(0.0, f64::from(most.max(1)) - 1.0);
    (on(at.x - area.loc.x, w), on(at.y - area.loc.y, h))
}

impl Knead {
    fn visit_here(&self) -> Option<&Visit> {
        let here = |v: &&Visit| v.screen == self.output.name();
        self.visit.as_ref().filter(here)
    }

    /// An agent's desktop has this screen now.
    pub fn is_away(&self) -> bool {
        !self.locked() && self.visit_here().is_some()
    }

    pub fn visit_desk(&mut self, name: &str) -> Result<(), String> {
        let size = self.desk_size(name)?;
        self.leave_desk();
        let keys = self.seat.get_keyboard().map(|keyboard| {
            keyboard.with_xkb_state(self, |keys| {
                let xkb = keys.xkb().lock().ok()?;
                // SAFETY: the keymap does not outlive the lock on it.
                let map = unsafe { xkb.keymap() };
                Some(map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
            })
        });
        self.hold_desk(name, Some(Hold::Taken))?;
        self.order_desk(name, Order::Show(true, keys.flatten()));
        self.stop_repeat();
        self.end_hint();
        self.stop_swiping();
        self.hide_keys();
        self.drop_grabs();
        self.held.mouse = None;
        self.world.drag_end();
        self.visit = Some(Visit {
            name: name.to_owned(),
            screen: self.output.name(),
            size,
            frame: None,
            turn: 0,
            hint: true,
            fingers: Vec::new(),
        });
        // Its own pointer is in the picture.
        self.gfx.set_cursor(None);
        let of = name.to_owned();
        self.timer(HINT, move |state| {
            if let Some(visit) = state.visit.as_mut().filter(|v| v.name == of) {
                visit.hint = false;
                state.redraw_visit();
            }
            TimeoutAction::Drop
        });
        self.refocus();
        self.repoint();
        self.move_there(self.pointer_at);
        self.redraw_visit();
        Ok(())
    }

    /// Back to the user's own desktop. The agent may go on.
    pub fn leave_desk(&mut self) {
        let Some(visit) = self.visit.take() else {
            return;
        };
        self.order_desk(&visit.name, Order::Show(false, None));
        // Fails only if that desktop is gone.
        let _ = self.hold_desk(&visit.name, None);
        self.show_cursor(self.cursor.clone());
        self.refocus();
        self.repoint();
        self.on(&visit.screen, Self::queue_redraw);
    }

    fn redraw_visit(&mut self) {
        if let Some(screen) = self.visit.as_ref().map(|v| v.screen.clone()) {
            self.on(&screen, Self::queue_redraw);
        }
    }

    pub fn visit_drew(&mut self, name: &str, frame: Shared) {
        // One that was on its way when the user left is dropped here.
        if let Some(visit) = self.visit.as_mut().filter(|v| v.name == name) {
            visit.frame = Some(frame);
            visit.turn += 1;
            self.redraw_visit();
        }
    }

    pub fn visit_scene(&self) -> Option<Vec<Item>> {
        let visit = self.visit_here()?;
        let look = &self.world.look;
        let screen = self.screen_size();
        let mut items = Vec::new();
        if visit.hint {
            let key = if self.tty.is_some() { "Super" } else { "Alt" };
            let (w, h) = (380.0, 40.0);
            let middle = Point::from((screen.w / 2.0, 36.0));
            items.push(Item::Label(Label {
                key: ("visit", 0),
                text: format!("{key}+Escape leaves {}", visit.name),
                at: middle,
                align: Align::Centre,
                size: look.theme.drop_text,
                spacing: 0.0,
                width: w - 24.0,
                scale: 1.0,
                colour: look.text,
                alpha: 1.0,
            }));
            items.push(Item::Panel(Panel {
                key: ("visit", 0),
                rect: Rectangle::new(middle - Point::from((w / 2.0, h / 2.0)), (w, h).into()),
                radius: h / 2.0,
                colour: look.panel,
                alpha: 1.0,
                border: None,
                join: None,
            }));
        }
        if let Some(frame) = &visit.frame {
            items.push(Item::Mirror(Mirror {
                frame: frame.clone(),
                turn: visit.turn,
                area: fit(visit.size, screen).0,
            }));
        }
        items.push(Item::Panel(Panel {
            key: ("visit", 1),
            rect: Rectangle::from_size(screen),
            radius: 0.0,
            colour: [0.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            border: None,
            join: None,
        }));
        Some(items)
    }

    // Input

    /// Do this in the desktop the user is in.
    pub fn do_there(&self, deed: Deed) {
        if let Some(visit) = &self.visit {
            self.order_desk(&visit.name, Order::Do(deed));
        }
    }

    fn move_there(&mut self, to: Point<f64, Logical>) {
        let screen = self.screen_size();
        self.pointer_at = (to.x.clamp(0.0, screen.w), to.y.clamp(0.0, screen.h)).into();
        if let Some(visit) = &self.visit {
            let (x, y) = inside(self.pointer_at, visit.size, screen);
            self.do_there(Deed::Move(x, y));
        }
    }

    /// Everything but keys, which [`Self::key`] sorts out, and what is about
    /// the computer itself. Returns the event if it is not for the desktop.
    pub fn input_there<B: InputBackend>(&mut self, event: InputEvent<B>) -> Option<InputEvent<B>> {
        let screen = self.visit.as_ref().map(|v| v.screen.clone())?;
        if !self.screens().contains(&screen) {
            self.leave_desk();
            return Some(event);
        }
        match event {
            InputEvent::Keyboard { .. }
            | InputEvent::SwitchToggle { .. }
            | InputEvent::DeviceAdded { .. }
            | InputEvent::DeviceRemoved { .. } => return Some(event),
            InputEvent::PointerMotion { event } => {
                self.move_there(self.pointer_at + event.delta());
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let size = self.screen_size().to_i32_round();
                self.move_there(event.position_transformed(size));
            }
            InputEvent::PointerButton { event } => {
                self.do_there(Deed::Button(event.button_code(), event.state()));
            }
            InputEvent::PointerAxis { event } => {
                self.do_there(Deed::Wheel(self.axis_frame(&event)));
            }
            // One finger is a mouse. Three are the way out.
            InputEvent::TouchDown { event } => {
                let at = self.touched_at(&event) - self.corner();
                let visit = self.visit.as_mut()?;
                visit.fingers.push(event.slot());
                match visit.fingers.len() {
                    1 => {
                        self.move_there(at);
                        self.do_there(Deed::Button(LEFT, ButtonState::Pressed));
                    }
                    3 => self.leave_desk(),
                    _ => {}
                }
            }
            InputEvent::TouchMotion { event } => {
                let at = self.touched_at(&event) - self.corner();
                if self.visit.as_ref()?.fingers.first() == Some(&event.slot()) {
                    self.move_there(at);
                }
            }
            InputEvent::TouchUp { event } => {
                let visit = self.visit.as_mut()?;
                let first = visit.fingers.first() == Some(&event.slot());
                visit.fingers.retain(|f| *f != event.slot());
                if first {
                    self.do_there(Deed::Button(LEFT, ButtonState::Released));
                }
            }
            InputEvent::TouchCancel { .. } => {
                let visit = self.visit.as_mut()?;
                if !std::mem::take(&mut visit.fingers).is_empty() {
                    self.do_there(Deed::Button(LEFT, ButtonState::Released));
                }
            }
            _ => {}
        }
        None
    }

    // From here on it is the desktop.

    /// The user came or left.
    pub fn show_frames(&mut self, on: bool, keys: Option<String>) {
        if let Some(hidden) = &mut self.hidden {
            hidden.shown = on;
        }
        if let (Some(keys), Some(keyboard)) = (keys, self.seat.get_keyboard())
            && let Err(error) = keyboard.set_keymap_from_string(self, keys)
        {
            warn!("the user's keyboard layout: {error}");
        }
        if on {
            return self.queue_redraw();
        }
        // Nothing may stay pressed that cannot be let go of.
        if let Some(keyboard) = self.seat.get_keyboard() {
            for code in keyboard.pressed_keys() {
                self.send_code(code, KeyState::Released);
            }
        }
        let held = self.hidden.as_mut().map(|h| std::mem::take(&mut h.buttons));
        for button in held.unwrap_or_default() {
            self.button(button, ButtonState::Released, InputTime::now());
        }
        self.gfx.drop_frames();
    }

    pub fn show_frame(&mut self, items: &[Item]) {
        if !self.hidden.as_ref().is_some_and(|h| h.shown) {
            return;
        }
        let scale = self.scale();
        match self.gfx.frame(items, scale) {
            Ok(Some(frame)) => self.send_frame(frame),
            Ok(None) => {
                self.timer(AGAIN, |state| {
                    state.queue_redraw();
                    TimeoutAction::Drop
                });
            }
            Err(error) => warn!("a frame for the user: {error:#}"),
        }
    }

    pub fn do_here(&mut self, deed: Deed) {
        match deed {
            Deed::Move(x, y) => {
                let _ = self.point(x, y);
            }
            Deed::Button(button, state) => {
                if let Some(hidden) = &mut self.hidden {
                    hidden.buttons.retain(|b| *b != button);
                    if state == ButtonState::Pressed {
                        hidden.buttons.push(button);
                    }
                }
                self.button(button, state, InputTime::now());
            }
            Deed::Wheel(frame) => {
                if let Some(pointer) = self.seat.get_pointer() {
                    pointer.axis(self, frame);
                    pointer.frame(self);
                }
            }
            Deed::Key(code, state) => {
                let held = self.seat.get_keyboard().map(|k| k.pressed_keys());
                let down = held.is_some_and(|h| h.contains(&code));
                // One that went down before the user came is not let go here.
                if down == (state == KeyState::Released) {
                    self.send_code(code, state);
                }
            }
        }
    }
}

/// The keys that lead back out.
pub fn leaves(held: Mods, main: Mods, names: &[String]) -> bool {
    held == main && names.iter().any(|n| n == "Escape")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_keeps_its_shape_on_any_screen() {
        let (area, part) = fit((1280, 800), (1920.0, 1200.0).into());
        assert_eq!(
            (area.loc.x, area.loc.y, area.size.w, part),
            (0.0, 0.0, 1920.0, 1.5)
        );
        let (area, _) = fit((1000, 1000), (1920.0, 1200.0).into());
        assert_eq!(
            (area.loc.x, area.size.w, area.size.h),
            (360.0, 1200.0, 1200.0)
        );
    }

    #[test]
    fn the_mouse_lands_where_it_points() {
        let screen = (1920.0, 1200.0).into();
        assert_eq!(
            inside((960.0, 600.0).into(), (1280, 800), screen),
            (640.0, 400.0)
        );
        assert_eq!(
            inside((1920.0, 1200.0).into(), (1280, 800), screen),
            (1279.0, 799.0)
        );
        // On the black beside it.
        assert_eq!(
            inside((10.0, 600.0).into(), (1000, 1000), screen),
            (0.0, 500.0)
        );
    }
}
