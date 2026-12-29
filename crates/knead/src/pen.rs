//! Pens on a screen or a drawing tablet. Apps that know about pens get all of
//! it, with pressure and tilt. For the rest, and for what is ours, a pen does
//! what the mouse would.

use smithay::{
    backend::input::{
        AbsolutePositionEvent, ButtonState, InputBackend, InputTime, ProximityState,
        TabletToolEvent, TabletToolProximityEvent, TabletToolTipState,
    },
    input::tablet::{
        TabletDescriptor, TabletSeatHandler, TabletSeatTrait,
        tool::{
            AxisFrame, ButtonEvent, DownEvent, MotionEvent, ProximityInEvent, ProximityOutEvent,
            TabletToolHandle, UpEvent,
        },
    },
    input::{pointer::CursorImageStatus, tablet::tool::GrabStartData},
    reexports::wayland_server::Resource,
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

use knead_core::WindowId;

use crate::{
    focus::Under,
    input::{LEFT, Mouse},
    state::{Hit, Knead},
};

const RIGHT: u32 = 273;
const MIDDLE: u32 = 274;
/// The lower button of a pen, from `linux/input-event-codes.h`.
const STYLUS: u32 = 0x14b;
/// How far a tap can move.
const STILL: f64 = 12.0;

type Tool = TabletToolHandle<Knead>;

/// What the tip is on the screen for.
#[derive(Clone, Copy, Default, PartialEq)]
enum Use {
    #[default]
    Nothing,
    App,
    /// It does what the left mouse button would.
    Mouse,
    /// It moves or resizes a window that an app asked to be moved.
    Window,
}

#[derive(Default)]
pub struct Pen {
    using: Use,
    /// It is close enough to be seen, so a hand on the screen is only resting.
    pub near: bool,
    /// It is used on the screen itself, and not on a tablet beside it.
    pub on_screen: bool,
    from: Point<f64, Logical>,
    /// Buttons that are down, and what the mouse was told instead, if it was.
    buttons: Vec<(u32, Option<u32>)>,
    /// What it was last over. It stays there while a button is down.
    over: Option<(Under, At)>,
    /// The app under it has the pen, and the mouse is on nothing.
    in_app: bool,
}

fn axes<B: InputBackend>(event: &impl TabletToolEvent<B>, tilt: (f64, f64)) -> AxisFrame {
    AxisFrame {
        pressure: event.pressure_has_changed().then(|| event.pressure()),
        distance: event.distance_has_changed().then(|| event.distance()),
        tilt: event.tilt_has_changed().then_some(tilt),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event.slider_has_changed().then(|| event.slider_position()),
        wheel: event
            .wheel_has_changed()
            .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
    }
}

impl TabletSeatHandler for Knead {
    type ToolFocus = Under;

    fn tablet_tool_image(
        &mut self,
        _: &smithay::backend::input::TabletToolDescriptor,
        image: CursorImageStatus,
    ) {
        self.show_cursor(image);
    }
}

impl Knead {
    /// Where a pen is on the current screen, after going to the one it is on.
    fn pen_at<B: InputBackend>(&mut self, event: &impl AbsolutePositionEvent<B>) -> At {
        let at = if self.pen.on_screen {
            self.touched_at(event)
        } else {
            let size = smithay::utils::Size::<f64, Logical>::from((self.place.w, self.place.h));
            event.position_transformed(size.to_i32_round()) + self.corner()
        };
        self.travel(at)
    }

    /// Which way it leans, as seen on a screen that may be turned.
    fn lean(&mut self, tilt: (f64, f64)) -> (f64, f64) {
        let length = tilt.0.hypot(tilt.1);
        if !self.pen.on_screen || length == 0.0 {
            return tilt;
        }
        let name = self.touch.screen.clone();
        let Some(screen) = self.gfx.screen() else {
            return tilt;
        };
        let seen = |by: (f64, f64)| {
            let from = |(w, h): (u16, u16)| (f64::from(w) / 2.0 + by.0, f64::from(h) / 2.0 + by.1);
            screen.touched(name.as_deref(), from).map(|(_, at)| at)
        };
        let (Some(a), Some(b)) = (seen((0.0, 0.0)), seen(tilt)) else {
            return tilt;
        };
        let (x, y) = (b.0 - a.0, b.1 - a.1);
        let now = x.hypot(y).max(f64::EPSILON);
        (x * length / now, y * length / now)
    }

    /// What is under a pen, if its app knows about pens.
    fn pen_target(&self, tool: &Tool, hit: Option<Hit>) -> Option<(Under, At)> {
        let target = self.target_of(hit)?;
        let client = target.0.surface.client()?;
        let knows = tool.client_tools(&client).next().is_some();
        knows.then_some(target)
    }

    pub fn pen_near<B: InputBackend>(&mut self, event: &impl TabletToolProximityEvent<B>) {
        let seat = self.seat.tablet_seat();
        let dh = self.display.clone();
        let time = event.time();
        let tool = seat
            .get_tool(&event.tool())
            .unwrap_or_else(|| seat.add_wp_tool(self, &dh, &event.tool()));
        if event.state() == ProximityState::Out {
            self.pen_lifted(&tool, time);
            for (button, _) in self.pen.buttons.clone() {
                self.pen_button(&tool, button, ButtonState::Released, time);
            }
            let serial = SERIAL_COUNTER.next_serial();
            tool.proximity_out(self, &ProximityOutEvent { serial, time });
            tool.frame(self, time);
            self.pen.near = false;
            self.pen.in_app = false;
            self.pen.over = None;
            // Nothing is left there to point with.
            self.touch.last = self.pen.on_screen;
            return self.queue_redraw();
        }
        self.fingers_gone();
        self.pen.near = true;
        self.touch.last = false;
        let here = self.pen_at(event);
        let about = TabletDescriptor::from(&event.device());
        let tablet = seat
            .get_tablet(&about)
            .unwrap_or_else(|| seat.add_wp_tablet(&dh, &about));
        let target = self.pen_target(&tool, self.under(here));
        let axis = Some(axes(event, self.lean(event.tilt())));
        let enter = ProximityInEvent {
            location: here + self.corner(),
            axis,
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        tool.proximity_in(self, target, tablet, &enter);
        self.pen_to(&tool, here, time);
        tool.frame(self, time);
    }

    pub fn pen_moved<B: InputBackend>(&mut self, event: &impl TabletToolEvent<B>) {
        let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else {
            return;
        };
        let here = self.pen_at(event);
        self.pen_to(&tool, here, event.time());
        let axes = axes(event, self.lean(event.tilt()));
        tool.axis(self, axes);
        tool.frame(self, event.time());
    }

    fn pen_to(&mut self, tool: &Tool, here: At, time: InputTime) {
        let hit = match self.pen.using {
            Use::Mouse | Use::Window => None,
            _ => self.under(here),
        };
        let held = self.pen.buttons.iter().any(|(_, mouse)| mouse.is_none());
        let target = match self.pen.over.clone().filter(|_| held) {
            Some(over) => Some(over),
            None => self.pen_target(tool, hit),
        };
        self.pen.over.clone_from(&target);
        let app = target.is_some() || self.pen.using == Use::App;
        let event = MotionEvent {
            location: here + self.corner(),
            serial: SERIAL_COUNTER.next_serial(),
            time,
        };
        tool.motion(self, target, &event);
        if !app {
            self.pen.in_app = false;
            return self.pointer(here, time);
        }
        self.pointer_at = here;
        self.queue_redraw();
        // The app should not also see a mouse there.
        if !std::mem::replace(&mut self.pen.in_app, true)
            && let Some(pointer) = self.seat.get_pointer().filter(|p| !p.is_grabbed())
        {
            let away = smithay::input::pointer::MotionEvent {
                location: here + self.corner(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            };
            pointer.motion(self, None, &away);
            pointer.frame(self);
        }
    }

    pub fn pen_tip<B: InputBackend>(
        &mut self,
        event: &impl TabletToolEvent<B>,
        state: TabletToolTipState,
    ) {
        let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else {
            return;
        };
        // How it is held may have changed with it, and nothing else says so.
        self.pen_moved(event);
        let time = event.time();
        match state {
            TabletToolTipState::Down => self.pen_lands(&tool, time),
            TabletToolTipState::Up => self.pen_lifted(&tool, time),
        }
        tool.frame(self, time);
    }

    fn pen_lands(&mut self, tool: &Tool, time: InputTime) {
        let here = self.pointer_at;
        self.pen.from = here;
        let hit = self.under(here);
        self.leave_menu(hit.as_ref());
        // Holding Super and the like is for us, as it is with the mouse.
        if !self.pen.in_app || self.moves_windows(LEFT) {
            self.pen.using = Use::Mouse;
            return self.button(LEFT, ButtonState::Pressed, time);
        }
        self.pen.using = Use::App;
        if !self.locked() {
            self.press_on(hit.as_ref());
        }
        self.held.pressed_at = Some(here);
        let serial = SERIAL_COUNTER.next_serial();
        tool.down(self, &DownEvent { serial, time });
    }

    fn pen_lifted(&mut self, tool: &Tool, time: InputTime) {
        let using = std::mem::take(&mut self.pen.using);
        match using {
            Use::Nothing => return,
            Use::App => {
                let serial = SERIAL_COUNTER.next_serial();
                tool.up(self, &UpEvent { serial, time });
            }
            Use::Mouse => self.button(LEFT, ButtonState::Released, time),
            Use::Window => self.let_go(),
        }
        let moved = self.pointer_at - self.pen.from;
        if moved.x.hypot(moved.y) < STILL {
            self.text_changed(true);
        }
    }

    pub fn pen_button(&mut self, tool: &Tool, button: u32, state: ButtonState, time: InputTime) {
        let down = self.pen.buttons.iter().position(|(b, _)| *b == button);
        let mouse = match (state, down) {
            (ButtonState::Pressed, None) => {
                let other = if button == STYLUS { RIGHT } else { MIDDLE };
                let mouse = (!self.pen.in_app).then_some(other);
                self.pen.buttons.push((button, mouse));
                mouse
            }
            (ButtonState::Released, Some(i)) => self.pen.buttons.swap_remove(i).1,
            _ => return,
        };
        if let Some(mouse) = mouse {
            return self.button(mouse, state, time);
        }
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            button,
            state,
            time,
        };
        tool.button(self, &event);
        tool.frame(self, time);
    }

    /// An app wants the window that the pen is on to be moved or resized.
    /// Returns whether it was right to ask.
    pub fn pen_takes(
        &mut self,
        serial: Serial,
        id: WindowId,
        theirs: impl Fn(&Under) -> bool,
        mouse: impl FnOnce(WindowId) -> Mouse,
    ) -> bool {
        let start = |t: &Tool| -> Option<GrabStartData<Self>> { t.grab_start_data() };
        let tools = self.seat.tablet_seat().get_tools();
        let held = tools.values().find(|t| {
            let on = start(t).and_then(|s| s.focus);
            t.has_grab(serial) && on.is_some_and(|(under, _)| theirs(&under))
        });
        let Some(tool) = held.filter(|_| self.pen.using == Use::App) else {
            return false;
        };
        let (serial, time) = (SERIAL_COUNTER.next_serial(), InputTime::now());
        tool.up(self, &UpEvent { serial, time });
        tool.frame(self, time);
        self.pen.using = Use::Window;
        self.take_mouse(id, mouse(id));
        true
    }
}

type At = Point<f64, Logical>;
