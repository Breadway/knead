use std::time::Duration;

use knead_core::{
    Action, WindowId,
    config::{Bind, Mods, Trigger},
};
use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputEvent, KeyState,
            KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
        },
        winit::WinitInput,
    },
    input::{
        keyboard::{FilterResult, Keycode, ModifiersState, xkb},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::calloop::{RegistrationToken, timer::TimeoutAction},
    utils::{Logical, Point, SERIAL_COUNTER},
};
use tracing::warn;

use crate::state::Knead;

const REPEAT_DELAY: Duration = Duration::from_millis(300);
const REPEAT_EVERY: Duration = Duration::from_millis(33);

/// Keys and buttons that Knead has taken for itself.
#[derive(Default)]
pub struct Held {
    keys: Vec<Keycode>,
    repeat: Option<RegistrationToken>,
    pub mouse: Option<Mouse>,
    /// Part of a wheel click, for touchpads and fine wheels.
    wheel: f64,
}

#[derive(Clone, Copy)]
pub enum Mouse {
    Drag,
    Resize(WindowId),
}

fn mods(m: &ModifiersState) -> Mods {
    Mods {
        logo: m.logo,
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
    }
}

fn to_core(p: Point<f64, Logical>) -> knead_core::Point {
    knead_core::Point { x: p.x, y: p.y }
}

impl Knead {
    fn find_bind(&self, wanted: Mods, is: impl Fn(&Trigger) -> bool) -> Option<Bind> {
        self.binds
            .iter()
            .find(|b| b.mods == wanted && is(&b.trigger))
            .cloned()
    }

    fn act_or_warn(&mut self, action: &Action) {
        if let Err(why) = self.act(action) {
            tracing::debug!("{action:?}: {why}");
            if matches!(action, Action::Exec { .. }) {
                warn!("not run: {why}");
            }
        }
    }

    pub fn stop_repeat(&mut self) {
        if let Some(token) = self.held.repeat.take() {
            self.handle.remove(token);
        }
    }

    pub fn input(&mut self, event: InputEvent<WinitInput>) {
        match event {
            InputEvent::Keyboard { event } => self.key(&event),
            InputEvent::PointerMotionAbsolute { event } => {
                let size = self.output.current_mode().map_or((1, 1).into(), |m| m.size);
                let size = size.to_f64().to_logical(self.scale()).to_i32_round();
                self.pointer(event.position_transformed(size), event.time());
            }
            InputEvent::PointerButton { event } => {
                self.button(event.button_code(), event.state(), event.time());
            }
            InputEvent::PointerAxis { event } => self.wheel(&event),
            _ => {}
        }
    }

    fn key(&mut self, event: &impl KeyboardKeyEvent<WinitInput>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let (code, pressed) = (event.key_code(), event.state() == KeyState::Pressed);
        self.stop_repeat();
        let bind = keyboard.input(
            self,
            code,
            event.state(),
            SERIAL_COUNTER.next_serial(),
            event.time(),
            |state, modifiers, key| {
                if !pressed {
                    let ours = state.held.keys.iter().position(|k| *k == code);
                    return match ours {
                        Some(at) => {
                            state.held.keys.swap_remove(at);
                            FilterResult::Intercept(None)
                        }
                        None => FilterResult::Forward,
                    };
                }
                let names: Vec<String> = key
                    .raw_syms()
                    .iter()
                    .map(|s| xkb::keysym_get_name(*s))
                    .collect();
                let bind = state.find_bind(mods(modifiers), |t| match t {
                    Trigger::Key(name) => names.iter().any(|n| n.eq_ignore_ascii_case(name)),
                    _ => false,
                });
                match bind {
                    Some(bind) => {
                        state.held.keys.push(code);
                        FilterResult::Intercept(Some(bind))
                    }
                    None => FilterResult::Forward,
                }
            },
        );
        let Some(Some(bind)) = bind else { return };
        self.act_or_warn(&bind.action);
        if bind.repeat {
            self.held.repeat = self.timer(REPEAT_DELAY, move |state| {
                state.act_or_warn(&bind.action);
                TimeoutAction::ToDuration(REPEAT_EVERY)
            });
        }
    }

    fn pointer<T>(&mut self, at: Point<f64, Logical>, time: T)
    where
        T: Into<smithay::backend::input::InputTime>,
    {
        let moved = at - self.pointer_at;
        self.pointer_at = at;
        match self.held.mouse {
            Some(Mouse::Drag) => {
                self.world.drag_move(to_core(at));
                self.changed();
            }
            Some(Mouse::Resize(id)) => {
                self.world.resize(id, moved.x, moved.y);
                self.changed();
            }
            None => {}
        }
        let under = match self.held.mouse {
            Some(_) => None,
            None => self.under(at),
        };
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // Focus follows the mouse, but only when the mouse really moves.
        if let Some((id, _)) = &under
            && (moved.x, moved.y) != (0.0, 0.0)
            && !pointer.is_grabbed()
            && self.world.focused() != Some(*id)
        {
            self.world.focus(*id);
            self.changed();
            self.refocus();
        }
        pointer.motion(
            self,
            under.and_then(|(_, surface)| surface),
            &MotionEvent {
                location: at,
                serial: SERIAL_COUNTER.next_serial(),
                time: time.into(),
            },
        );
        pointer.frame(self);
    }

    /// Windows moved under a still pointer: tell the app now beneath it, and
    /// leave the keyboard where it was.
    pub fn repoint(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if self.held.mouse.is_some() || pointer.is_grabbed() {
            return;
        }
        let at = self.pointer_at;
        let surface = self.under(at).and_then(|(_, surface)| surface);
        pointer.motion(
            self,
            surface,
            &MotionEvent {
                location: at,
                serial: SERIAL_COUNTER.next_serial(),
                time: smithay::backend::input::InputTime::now(),
            },
        );
        pointer.frame(self);
    }

    /// Start moving or resizing a window with the mouse.
    pub fn take_mouse(&mut self, id: WindowId, mouse: Mouse) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let now = smithay::backend::input::InputTime::now();
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), now);
        self.held.mouse = Some(mouse);
        if matches!(mouse, Mouse::Drag) {
            self.world.drag_start(id, to_core(self.pointer_at));
        }
        self.pointer(self.pointer_at, now);
        self.changed();
    }

    fn button(
        &mut self,
        button: u32,
        state: ButtonState,
        time: smithay::backend::input::InputTime,
    ) {
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard())
        else {
            return;
        };
        if state == ButtonState::Pressed && self.held.mouse.is_none() {
            let bind = self.find_bind(mods(&keyboard.modifier_state()), |t| {
                *t == Trigger::Button(button)
            });
            let under = self.under(self.pointer_at).map(|(id, _)| id);
            match (bind.map(|b| b.action), under) {
                (Some(Action::Drag), Some(id)) => self.take_mouse(id, Mouse::Drag),
                (Some(Action::Resize), Some(id)) => self.take_mouse(id, Mouse::Resize(id)),
                (Some(Action::Drag | Action::Resize), None) | (None, _) => {}
                (Some(other), _) => self.act_or_warn(&other),
            }
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        if state == ButtonState::Released && self.held.mouse.take().is_some() {
            self.world.drag_end();
            self.changed();
            self.refocus();
            self.repoint();
        }
    }

    fn wheel(&mut self, event: &impl PointerAxisEvent<WinitInput>) {
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard())
        else {
            return;
        };
        let amount = |axis| {
            event
                .amount(axis)
                .or_else(|| event.amount_v120(axis).map(|v| v * 15.0 / 120.0))
                .unwrap_or(0.0)
        };
        let vertical = amount(Axis::Vertical);
        let held = mods(&keyboard.modifier_state());
        let trigger = if vertical > 0.0 {
            Trigger::WheelDown
        } else {
            Trigger::WheelUp
        };
        if vertical != 0.0
            && let Some(bind) = self.find_bind(held, |t| *t == trigger)
        {
            self.held.wheel += vertical;
            if self.held.wheel.abs() >= 15.0 {
                self.held.wheel = 0.0;
                self.act_or_warn(&bind.action);
            }
            return;
        }
        self.held.wheel = 0.0;

        let mut frame = AxisFrame::new(event.time()).source(event.source());
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let value = amount(axis);
            if value != 0.0 {
                frame = frame.value(axis, value);
                if let Some(steps) = event.amount_v120(axis) {
                    frame = frame.v120(axis, steps as i32);
                }
            } else if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}
