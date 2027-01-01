use std::time::Duration;

use knead_core::{
    Action, Direction, Rect, WindowId, WorkspaceRef,
    config::{Bind, Follow, Mods, Trigger},
};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
        GestureEndEvent, GesturePinchUpdateEvent as _, GestureSwipeUpdateEvent, InputBackend,
        InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, Switch,
        SwitchState, SwitchToggleEvent, TabletToolButtonEvent, TabletToolEvent, TabletToolTipEvent,
        TouchEvent,
    },
    input::{
        keyboard::{FilterResult, Keycode, ModifiersState, xkb},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, MotionEvent,
            PointerHandle,
        },
        tablet::TabletSeatTrait,
    },
    reexports::{
        calloop::{RegistrationToken, timer::TimeoutAction},
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, SERIAL_COUNTER, Size},
};
use tracing::warn;

use crate::{
    focus::Under,
    state::{Hit, Knead},
    tty,
    visit::{self, Deed},
};

/// The left mouse button.
pub const LEFT: u32 = 272;
const REPEAT_DELAY: Duration = Duration::from_millis(300);
const REPEAT_EVERY: Duration = Duration::from_millis(33);

/// Keys and buttons that Knead has taken for itself.
#[derive(Default)]
pub struct Held {
    keys: Vec<Keycode>,
    repeat: Option<RegistrationToken>,
    pub mouse: Option<Mouse>,
    /// How many mouse buttons are down.
    buttons: u32,
    /// Part of a wheel click, for touchpads and fine wheels.
    wheel: f64,
    /// Where a button was last pressed, unless a key was pressed since. New
    /// windows grow from here.
    pub pressed_at: Option<Point<f64, Logical>>,
    /// Ends a swipe made by scrolling, which has no end of its own.
    swiping: Option<RegistrationToken>,
    /// A swipe on the touchpad that is ours.
    pub gesture: Option<Swipe>,
    /// Super is down and nothing else has been pressed since.
    alone: bool,
    hint_timer: Option<RegistrationToken>,
    hinting: bool,
}

/// How long to hold Super before the shortcuts show.
const HINT_AFTER: Duration = Duration::from_millis(550);

/// How far a press must move to become a drag.
const DRAG_AFTER: f64 = 6.0;
/// How far fingers move to go from one workspace to the next.
const SWIPE_LENGTH: f64 = 700.0;
/// How far fingers move up to open the overview.
const REVEAL_LENGTH: f64 = 320.0;
/// How far fingers move before it is clear which way they are going.
const DECIDE_AFTER: f64 = 12.0;

/// Which way three fingers are going. It is settled once for each swipe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Swipe {
    Unsure(f64, f64),
    Sideways,
    /// Up to the overview, or down from it.
    Upright,
}

impl Swipe {
    /// Returns how far to go: sideways, and up.
    pub fn moved(&mut self, dx: f64, dy: f64) -> (f64, f64) {
        match self {
            Self::Sideways => (dx, 0.0),
            Self::Upright => (0.0, -dy),
            Self::Unsure(x, y) => {
                (*x, *y) = (*x + dx, *y + dy);
                let (x, y) = (*x, *y);
                if x.hypot(y) < DECIDE_AFTER {
                    return (0.0, 0.0);
                }
                *self = if x.abs() >= y.abs() {
                    Self::Sideways
                } else {
                    Self::Upright
                };
                self.moved(x, y)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Mouse {
    /// Pressed on something of ours: a click unless it moves.
    Press {
        window: Option<WindowId>,
        tab: bool,
        workspace: Option<usize>,
        at: Point<f64, Logical>,
    },
    Drag,
    Resize {
        id: WindowId,
        left: bool,
        top: bool,
    },
}

fn mods(m: &ModifiersState) -> Mods {
    Mods {
        logo: m.logo,
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
    }
}

fn surface_of(hit: Option<Hit>) -> Option<(WlSurface, Point<f64, Logical>)> {
    match hit? {
        Hit::Window(_, surface) => surface,
        Hit::Layer(surface, at) => Some((surface, at)),
        _ => None,
    }
}

/// What BOS binds to lock the screen is a command.
fn locks(action: &Action) -> bool {
    match action {
        Action::Lock => true,
        Action::Exec { command } => command.trim() == "loginctl lock-session",
        _ => false,
    }
}

fn to_core(p: Point<f64, Logical>) -> knead_core::Point {
    knead_core::Point { x: p.x, y: p.y }
}

impl Knead {
    /// Apps and Smithay count from the corner of the desk.
    pub fn target_of(&self, hit: Option<Hit>) -> Option<(Under, Point<f64, Logical>)> {
        let (surface, at) = surface_of(hit)?;
        Some((self.target(surface), at + self.corner()))
    }

    fn find_bind(&self, wanted: Mods, is: impl Fn(&Trigger) -> bool) -> Option<Bind> {
        self.binds
            .iter()
            .find(|b| b.mods == wanted && is(&b.trigger))
            .cloned()
    }

    /// Whether a mouse button is for moving windows, with the keys held now.
    pub fn moves_windows(&self, button: u32) -> bool {
        let held = self.seat.get_keyboard().map(|k| mods(&k.modifier_state()));
        let bind = held.and_then(|held| self.find_bind(held, |t| *t == Trigger::Button(button)));
        bind.is_some() && !self.locked()
    }

    fn act_or_warn(&mut self, action: &Action) {
        if let Err(why) = self.act(action) {
            tracing::debug!("{action:?}: {why}");
            if matches!(action, Action::Exec { .. }) {
                warn!("not run: {why}");
            }
        }
    }

    pub fn end_hint(&mut self) {
        if let Some(token) = self.held.hint_timer.take() {
            self.handle.remove(token);
        }
        if std::mem::take(&mut self.held.hinting) {
            self.broadcast("hints", &serde_json::json!({ "show": false }));
        }
    }

    pub fn stop_repeat(&mut self) {
        if let Some(token) = self.held.repeat.take() {
            self.handle.remove(token);
        }
    }

    pub fn input<B: InputBackend>(&mut self, event: InputEvent<B>) {
        self.someone_is_here(&event);
        let event = if self.visit.is_some() && !self.locked() {
            match self.input_there(event) {
                Some(event) => event,
                None => return,
            }
        } else {
            event
        };
        if self.touch.last
            && matches!(
                event,
                InputEvent::PointerMotion { .. }
                    | InputEvent::PointerMotionAbsolute { .. }
                    | InputEvent::PointerButton { .. }
                    | InputEvent::PointerAxis { .. }
            )
        {
            self.touch.last = false;
            self.queue_redraw();
        }
        match event {
            // It is the hand that holds the pen.
            InputEvent::TouchDown { .. } if self.pen.near => {}
            InputEvent::TouchDown { event } => self.finger_down(&event),
            InputEvent::TabletToolProximity { event } => self.pen_near(&event),
            InputEvent::TabletToolAxis { event } => self.pen_moved(&event),
            InputEvent::TabletToolTip { event } => self.pen_tip(&event, event.tip_state()),
            InputEvent::TabletToolButton { event } => {
                if let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) {
                    self.pen_button(&tool, event.button(), event.button_state(), event.time());
                }
            }
            InputEvent::TouchMotion { event } => {
                let at = self.touched_at(&event);
                self.finger_moves(event.slot(), at, event.time());
            }
            InputEvent::TouchUp { event } => self.finger_up(event.slot(), event.time()),
            InputEvent::TouchCancel { .. } => self.fingers_gone(),
            InputEvent::TouchFrame { .. } => self.fingers_told(),
            InputEvent::GestureSwipeBegin { .. } | InputEvent::GestureSwipeUpdate { .. }
                if self.locked() => {}
            InputEvent::Keyboard { event } => self.key(&event),
            InputEvent::PointerMotionAbsolute { event } => {
                // A drawing tablet, or a virtual machine: across every screen.
                let places = self.places();
                let least = |f: fn(&Rect) -> f64| places.iter().map(f).fold(f64::MAX, f64::min);
                let most = |f: fn(&Rect) -> f64| places.iter().map(f).fold(f64::MIN, f64::max);
                let (x, y) = (least(|r| r.x), least(|r| r.y));
                let size = (most(|r| r.x + r.w) - x, most(|r| r.y + r.h) - y);
                let at = event.position_transformed(Size::from(size).to_i32_round());
                let at = self.travel(at + Point::from((x, y)));
                self.pointer(at, event.time());
            }
            InputEvent::PointerMotion { event } => self.mouse_moved(&event),
            InputEvent::PointerButton { event } => {
                self.button(event.button_code(), event.state(), event.time());
            }
            InputEvent::PointerAxis { event } => self.wheel(&event),
            InputEvent::GestureSwipeBegin { event } => {
                self.held.gesture = (event.fingers() >= 3).then_some(Swipe::Unsure(0.0, 0.0));
            }
            InputEvent::GestureSwipeUpdate { event } => {
                let Some(swipe) = &mut self.held.gesture else {
                    return;
                };
                let (dx, up) = swipe.moved(event.delta_x(), event.delta_y());
                if dx != 0.0 {
                    self.swipe(-dx);
                } else if up != 0.0 {
                    self.world.reveal_by(up / REVEAL_LENGTH);
                    self.changed();
                }
            }
            InputEvent::GestureSwipeEnd { .. } => self.stop_swiping(),
            InputEvent::GesturePinchBegin { event } => {
                let event = GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    fingers: event.fingers(),
                };
                self.tell_app(|pointer, state| pointer.gesture_pinch_begin(state, &event));
            }
            InputEvent::GesturePinchUpdate { event } => {
                let event = GesturePinchUpdateEvent {
                    time: event.time(),
                    delta: event.delta(),
                    scale: event.scale(),
                    rotation: event.rotation(),
                };
                self.tell_app(|pointer, state| pointer.gesture_pinch_update(state, &event));
            }
            InputEvent::GesturePinchEnd { event } => {
                let event = GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    cancelled: event.cancelled(),
                };
                self.tell_app(|pointer, state| pointer.gesture_pinch_end(state, &event));
            }
            InputEvent::GestureHoldBegin { event } => {
                let event = GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    fingers: event.fingers(),
                };
                self.tell_app(|pointer, state| pointer.gesture_hold_begin(state, &event));
            }
            InputEvent::GestureHoldEnd { event } => {
                let event = GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time(),
                    cancelled: event.cancelled(),
                };
                self.tell_app(|pointer, state| pointer.gesture_hold_end(state, &event));
            }
            InputEvent::SwitchToggle { event } if event.switch() == Some(Switch::Lid) => {
                self.lid_closed = event.state() == SwitchState::On;
                self.use_monitors();
            }
            InputEvent::SwitchToggle { event } if event.switch() == Some(Switch::TabletMode) => {
                self.turning.tablet = event.state() == SwitchState::On;
                self.check_turning();
            }
            _ => {}
        }
    }

    fn tell_app(&mut self, tell: impl FnOnce(&PointerHandle<Self>, &mut Self)) {
        if let Some(pointer) = self.seat.get_pointer() {
            tell(&pointer, self);
        }
    }

    /// Fingers scrolled sideways by this much. Workspaces go the other way.
    fn swipe(&mut self, dx: f64) {
        self.mind_the_others();
        self.world
            .swipe_by(dx * self.screen_size().w / SWIPE_LENGTH);
        self.changed();
    }

    /// Whether the mouse can go to another screen, with what it holds.
    pub fn may_leave(&self) -> bool {
        match self.held.mouse {
            Some(Mouse::Drag) => !self.world.overview(),
            Some(_) => false,
            None => self.carrying.is_some() || self.held.buttons == 0,
        }
    }

    pub fn stop_swiping(&mut self) {
        match self.held.gesture.take() {
            Some(Swipe::Upright) => {
                self.world.reveal_end();
                self.changed();
                self.refocus();
                self.repoint();
            }
            Some(Swipe::Sideways) => self.swipe_end(),
            _ if self.held.swiping.is_some() => self.swipe_end(),
            _ => {}
        }
    }

    fn swipe_end(&mut self) {
        if let Some(token) = self.held.swiping.take() {
            self.handle.remove(token);
        }
        self.world.swipe_end();
        self.changed();
        self.refocus();
    }

    /// Keys while every workspace is on show. Apps see none of them.
    fn overview_key(&mut self, name: &str, shift: bool, text: Option<char>) {
        // Typing searches.
        if let Some(c) = text.filter(|c| c.is_alphabetic() || *c == '>') {
            self.broadcast("panel", &serde_json::json!({ "open": "find", "type": c }));
            return;
        }
        let number = name.parse().ok().filter(|n| (1..=9).contains(n));
        let action = match (number, name) {
            (Some(n), _) if shift => Action::Move {
                workspace: WorkspaceRef::Number(n),
            },
            (Some(n), _) => Action::Focus {
                direction: None,
                workspace: Some(WorkspaceRef::Number(n)),
            },
            (_, "Escape" | "Return" | "KP_Enter") => Action::Overview,
            (_, arrow) => {
                let direction = match arrow {
                    "Left" => Direction::Left,
                    "Right" => Direction::Right,
                    "Up" => Direction::Up,
                    "Down" => Direction::Down,
                    _ => return,
                };
                self.world.browse(direction);
                self.changed();
                self.refocus();
                return;
            }
        };
        self.act_or_warn(&action);
    }

    fn key<B: InputBackend>(&mut self, event: &impl KeyboardKeyEvent<B>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let (code, pressed) = (event.key_code(), event.state() == KeyState::Pressed);
        self.stop_repeat();
        self.use_own_keys();
        if pressed {
            self.held.pressed_at = None;
        }
        let bind = keyboard.input(
            self,
            code,
            event.state(),
            SERIAL_COUNTER.next_serial(),
            event.time(),
            |state, modifiers, key| {
                state.held.alone = false;
                if !pressed {
                    let ours = state.held.keys.iter().position(|k| *k == code);
                    return match ours {
                        Some(at) => {
                            state.held.keys.swap_remove(at);
                            FilterResult::Intercept(None)
                        }
                        None if state.visit.is_some() && !state.locked() => {
                            state.do_there(Deed::Key(code, KeyState::Released));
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
                // These work even when the screen is locked.
                let sym = key.modified_sym();
                if let Some(n) = tty::console(sym.raw()).filter(|_| state.tty.is_some()) {
                    state.held.keys.push(code);
                    state.go_to_console(n);
                    return FilterResult::Intercept(None);
                }
                if state.locked() {
                    return FilterResult::Forward;
                }
                // A way out that no config can take away.
                let leave = modifiers.ctrl && modifiers.alt && state.tty.is_some() && !state.login;
                if leave && names.iter().any(|n| n == "BackSpace") {
                    state.signal.stop();
                    return FilterResult::Intercept(None);
                }
                let main = Mods {
                    logo: true,
                    ..Mods::default()
                };
                if state.visit.is_some() {
                    let held = mods(modifiers);
                    let bind = state.find_bind(held, |t| match t {
                        Trigger::Key(name) => names.iter().any(|n| n.eq_ignore_ascii_case(name)),
                        _ => false,
                    });
                    if visit::leaves(held, state.usual(main), &names) {
                        state.held.keys.push(code);
                        // Not while the keyboard is being read.
                        state.handle.insert_idle(Self::leave_desk);
                        return FilterResult::Intercept(None);
                    }
                    // Locking always works.
                    if let Some(bind) = bind.filter(|b| locks(&b.action)) {
                        state.held.keys.push(code);
                        return FilterResult::Intercept(Some(Ok(bind)));
                    }
                    state.do_there(Deed::Key(code, KeyState::Pressed));
                    return FilterResult::Intercept(None);
                }
                state.held.alone = mods(modifiers) == state.usual(main)
                    && names
                        .iter()
                        .any(|n| n.starts_with("Super_") || n.starts_with("Alt_"));
                let mut bind = state.find_bind(mods(modifiers), |t| match t {
                    Trigger::Key(name) => names.iter().any(|n| n.eq_ignore_ascii_case(name)),
                    _ => false,
                });
                if state.keys_are_held() {
                    state.held.alone = false;
                    // Locking always works.
                    bind = bind.filter(|b| locks(&b.action));
                }
                match bind {
                    Some(bind) => {
                        state.held.keys.push(code);
                        FilterResult::Intercept(Some(Ok(bind)))
                    }
                    None if state.world.overview()
                        && state.layer_focus().is_none()
                        && !key.modified_sym().is_modifier_key() =>
                    {
                        state.held.keys.push(code);
                        let name = names.into_iter().next().unwrap_or_default();
                        let text = key.modified_sym().key_char();
                        FilterResult::Intercept(Some(Err((name, modifiers.shift, text))))
                    }
                    None => FilterResult::Forward,
                }
            },
        );
        self.end_hint();
        if self.held.alone && !self.subscribers.is_empty() {
            self.held.hint_timer = self.timer(HINT_AFTER, |state| {
                state.held.hint_timer = None;
                state.held.hinting = true;
                state.broadcast("hints", &serde_json::json!({ "show": true }));
                TimeoutAction::Drop
            });
        }
        let bind = match bind.flatten() {
            Some(Ok(bind)) => bind,
            Some(Err((name, shift, text))) => return self.overview_key(&name, shift, text),
            None => return,
        };
        self.act_or_warn(&bind.action);
        if bind.repeat {
            self.held.repeat = self.timer(REPEAT_DELAY, move |state| {
                state.act_or_warn(&bind.action);
                TimeoutAction::ToDuration(REPEAT_EVERY)
            });
        }
    }

    pub fn pointer<T>(&mut self, at: Point<f64, Logical>, time: T)
    where
        T: Into<smithay::backend::input::InputTime>,
    {
        if self.carrying.is_some() || self.gfx.draws_pointer() {
            self.queue_redraw();
        }
        // The very edge brings the bar, and it stays while the mouse is on it.
        let below = self.world.look.bar_depth() + 16.0;
        let at_bar = self.world.from_bar_edge(to_core(at)) < if self.at_bar { below } else { 2.0 };
        if self.at_bar != at_bar {
            self.at_bar = at_bar;
            if self.world.look.bar_autohide {
                self.queue_redraw();
            }
        }
        let moved = at - self.pointer_at;
        self.pointer_at = at;
        match self.held.mouse {
            Some(Mouse::Drag) => {
                self.world.drag_move(to_core(at));
                self.changed();
            }
            Some(Mouse::Resize { id, left, top }) => {
                self.world.resize_edge(id, moved.x, moved.y, left, top);
                self.changed();
            }
            Some(Mouse::Press {
                window: Some(id),
                at: from,
                ..
            }) if (at - from).x.hypot((at - from).y) > DRAG_AFTER => {
                self.held.mouse = Some(Mouse::Drag);
                self.world.drag_start(id, to_core(from));
                self.world.drag_move(to_core(at));
                self.changed();
            }
            _ => {}
        }
        let under = match self.held.mouse {
            Some(_) => None,
            None => self.under(at),
        };
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // Focus follows the mouse, but only when the mouse really moves.
        if self.world.look.follow_mouse == Follow::Moves
            && let Some(Hit::Window(id, _)) = &under
            && (moved.x, moved.y) != (0.0, 0.0)
            && !pointer.is_grabbed()
            && self.world.focused() != Some(*id)
            && self.world.takes_focus(*id)
        {
            self.world.focus(*id);
            self.changed();
            self.refocus();
        }
        let target = self.target_of(under);
        let event = MotionEvent {
            location: at + self.corner(),
            serial: SERIAL_COUNTER.next_serial(),
            time: time.into(),
        };
        pointer.motion(self, target.clone(), &event);
        // The first one after a menu has closed only ends its grab.
        if pointer.current_location() != event.location {
            pointer.motion(self, target, &event);
        }
        pointer.frame(self);
        self.give_mouse();
    }

    /// Windows moved under a still pointer: tell the app now beneath it, and
    /// leave the keyboard where it was.
    pub fn repoint(&mut self) {
        if self.active.is_some() {
            self.repoint_later = true;
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if self.held.mouse.is_some() || pointer.is_grabbed() {
            return;
        }
        let at = self.pointer_at;
        let surface = self.target_of(self.under(at));
        pointer.motion(
            self,
            surface,
            &MotionEvent {
                location: at + self.corner(),
                serial: SERIAL_COUNTER.next_serial(),
                time: smithay::backend::input::InputTime::now(),
            },
        );
        pointer.frame(self);
        self.give_mouse();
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

    fn press(&mut self, window: Option<WindowId>, tab: bool, workspace: Option<usize>) {
        self.held.mouse = Some(Mouse::Press {
            window,
            tab,
            workspace,
            at: self.pointer_at,
        });
    }

    fn click(&mut self, window: Option<WindowId>, tab: bool, workspace: Option<usize>) {
        let workspace = workspace.or_else(|| {
            (self.world.overview() && !tab)
                .then(|| self.world.workspace_at(to_core(self.pointer_at)))
                .flatten()
        });
        let action = match (window, workspace) {
            (Some(window), _) => Action::Show { window },
            (None, Some(n)) => Action::Focus {
                direction: None,
                workspace: Some(WorkspaceRef::Number(n as u32)),
            },
            (None, None) => return,
        };
        self.act_or_warn(&action);
    }

    /// Resize from the nearest edge. `whole` also takes the pointer's word for
    /// which edge that is; otherwise the far corner moves.
    pub fn grab_edge(&mut self, id: WindowId, whole: bool) {
        let near = |r: knead_core::Rect| {
            let c = r.centre();
            (self.pointer_at.x < c.x, self.pointer_at.y < c.y)
        };
        let (left, top) = self
            .world
            .target(id)
            .filter(|_| whole)
            .map_or((false, false), near);
        self.take_mouse(id, Mouse::Resize { id, left, top });
    }

    pub fn button(
        &mut self,
        button: u32,
        state: ButtonState,
        time: smithay::backend::input::InputTime,
    ) {
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard())
        else {
            return;
        };
        let keys = match state {
            _ if button != LEFT => false,
            ButtonState::Pressed => {
                self.held.mouse.is_none() && self.keys_down(None, self.pointer_at, time)
            }
            ButtonState::Released => self.keys_up(None, time),
        };
        if keys {
            return;
        }
        self.held.buttons = match state {
            ButtonState::Pressed => self.held.buttons + 1,
            ButtonState::Released => self.held.buttons.saturating_sub(1),
        };
        if state == ButtonState::Pressed {
            self.held.pressed_at = Some(self.pointer_at);
            self.end_hint();
        }
        if state == ButtonState::Pressed && self.held.mouse.is_none() && !self.locked() {
            let bind = self.find_bind(mods(&keyboard.modifier_state()), |t| {
                *t == Trigger::Button(button)
            });
            let hit = self.under(self.pointer_at);
            self.click_layer(match &hit {
                Some(Hit::Layer(surface, _)) => Some(surface),
                _ => None,
            });
            let id = match &hit {
                Some(Hit::Window(id, _) | Hit::Picture(id) | Hit::Tab(id)) => Some(*id),
                _ => None,
            };
            if let Some(Hit::Window(id, _)) = &hit
                && self.world.look.follow_mouse != Follow::Never
                && self.world.focused() != Some(*id)
                && self.world.takes_focus(*id)
            {
                self.world.focus(*id);
                self.changed();
                self.refocus();
            }
            let action = bind.map(|b| b.action);
            match (action, hit, id) {
                (Some(Action::Drag), _, Some(id)) => self.take_mouse(id, Mouse::Drag),
                (Some(Action::Resize), Some(Hit::Window(id, _)), _) => self.grab_edge(id, false),
                (Some(Action::Drag | Action::Resize), ..) => {}
                (Some(other), ..) => self.act_or_warn(&other),
                (None, Some(Hit::Window(id, None)), _)
                    if button == LEFT && self.world.look.resize_on_border =>
                {
                    self.grab_edge(id, true);
                }
                (None, Some(Hit::Workspace(n)), _) if button == LEFT => {
                    self.press(None, false, Some(n));
                }
                (None, Some(hit @ (Hit::Picture(_) | Hit::Tab(_))), id) if button == LEFT => {
                    self.press(id, matches!(hit, Hit::Tab(_)), None);
                }
                (None, ..) => {}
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
        if state == ButtonState::Released {
            self.let_go();
        }
    }

    /// The end of what the mouse was held for.
    pub fn let_go(&mut self) {
        let Some(mouse) = self.held.mouse.take() else {
            return;
        };
        match mouse {
            Mouse::Press {
                window,
                tab,
                workspace,
                ..
            } => self.click(window, tab, workspace),
            _ => self.world.drag_end(),
        }
        self.changed();
        self.refocus();
        self.repoint();
    }

    fn wheel<B: InputBackend>(&mut self, event: &impl PointerAxisEvent<B>) {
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
        if self.locked() {
            return;
        }
        // Super and two fingers sideways moves between workspaces.
        let sideways = amount(Axis::Horizontal);
        let main = Mods {
            logo: true,
            ..Mods::default()
        };
        if held == self.usual(main) && sideways.abs() > vertical.abs() * 1.2 {
            self.swipe(sideways);
            if let Some(token) = self.held.swiping.take() {
                self.handle.remove(token);
            }
            self.held.swiping = self.timer(Duration::from_millis(140), |state| {
                state.held.swiping = None;
                state.swipe_end();
                TimeoutAction::Drop
            });
            return;
        }
        if self.world.zoomed() && held == Mods::default() {
            return;
        }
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

        let frame = self.axis_frame(event);
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// How far a wheel or two fingers went, for an app.
    pub fn axis_frame<B: InputBackend>(&self, event: &impl PointerAxisEvent<B>) -> AxisFrame {
        let amount = |axis| {
            event
                .amount(axis)
                .or_else(|| event.amount_v120(axis).map(|v| v * 15.0 / 120.0))
                .unwrap_or(0.0)
        };
        let speed = self.tty.as_ref().map_or(1.0, |t| t.inputs.scroll_factor);
        let mut frame = AxisFrame::new(event.time()).source(event.source());
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let value = amount(axis) * speed;
            if value != 0.0 {
                frame = frame.value(axis, value);
                if let Some(steps) = event.amount_v120(axis) {
                    frame = frame.v120(axis, (steps * speed) as i32);
                }
            } else if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swipe_keeps_the_way_it_began() {
        let mut up = Swipe::Unsure(0.0, 0.0);
        assert_eq!(up.moved(2.0, -8.0), (0.0, 0.0), "not sure yet");
        assert_eq!(up.moved(1.0, -8.0), (0.0, 16.0), "nothing is lost");
        assert_eq!(up.moved(40.0, -3.0), (0.0, 3.0));
        assert_eq!(up.moved(0.0, 5.0), (0.0, -5.0), "down goes back");

        let mut side = Swipe::Unsure(0.0, 0.0);
        assert_eq!(side.moved(-20.0, 6.0), (-20.0, 0.0));
        assert_eq!(side.moved(-5.0, 30.0), (-5.0, 0.0));
    }
}
