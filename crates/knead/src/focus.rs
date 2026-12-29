//! What the keyboard and the pointer can be given to. X11 windows need telling
//! in X11's own way as well: about keys, and about things dropped on them.

use std::{borrow::Cow, sync::Arc};

use smithay::{
    backend::input::{InputTime, KeyState, TabletToolDescriptor},
    desktop::PopupKind,
    input::{
        Seat,
        dnd::{DndFocus, OfferData, Source},
        keyboard::{KeyboardTarget, KeysymHandle, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            PointerTarget, RelativeMotionEvent,
        },
        tablet::{
            Tablet,
            tool::{self, TabletToolTarget},
        },
        touch::{
            DownEvent, FrameMarker, MotionEvent as TouchMotion, OrientationEvent, ShapeEvent,
            TouchTarget, UpEvent,
        },
    },
    reexports::wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Logical, Point, Serial},
    wayland::{seat::WaylandFocus, selection::data_device::WlOfferData},
    xwayland::{X11Surface, xwm::XwmOfferData},
};

use crate::state::Knead;

#[derive(Debug, Clone, PartialEq)]
pub enum Focus {
    Surface(WlSurface),
    X11(Box<X11Surface>),
}

macro_rules! either {
    ($self:ident, $inner:ident => $does:expr) => {
        match $self {
            Focus::Surface($inner) => $does,
            Focus::X11($inner) => {
                let $inner = &**$inner;
                $does
            }
        }
    };
}

impl From<WlSurface> for Focus {
    fn from(surface: WlSurface) -> Self {
        Self::Surface(surface)
    }
}

impl From<PopupKind> for Focus {
    fn from(popup: PopupKind) -> Self {
        Self::Surface(popup.wl_surface().clone())
    }
}

impl IsAlive for Focus {
    fn alive(&self) -> bool {
        either!(self, f => f.alive())
    }
}

impl WaylandFocus for Focus {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Surface(surface) => Some(Cow::Borrowed(surface)),
            Self::X11(window) => window.wl_surface().map(Cow::Owned),
        }
    }
}

impl KeyboardTarget<Knead> for Focus {
    fn enter(
        &self,
        seat: &Seat<Knead>,
        data: &mut Knead,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        either!(self, f => KeyboardTarget::enter(f, seat, data, keys, serial));
    }

    fn leave(&self, seat: &Seat<Knead>, data: &mut Knead, serial: Serial) {
        either!(self, f => KeyboardTarget::leave(f, seat, data, serial));
    }

    fn key(
        &self,
        seat: &Seat<Knead>,
        data: &mut Knead,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: InputTime,
    ) {
        either!(self, f => KeyboardTarget::key(f, seat, data, key, state, serial, time));
    }

    fn key_repeat(
        &self,
        seat: &Seat<Knead>,
        data: &mut Knead,
        key: KeysymHandle<'_>,
        serial: Serial,
        time: InputTime,
    ) {
        either!(self, f => KeyboardTarget::key_repeat(f, seat, data, key, serial, time));
    }

    fn modifiers(
        &self,
        seat: &Seat<Knead>,
        data: &mut Knead,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        either!(self, f => KeyboardTarget::modifiers(f, seat, data, modifiers, serial));
    }
}

/// What is under the pointer, and the X11 window it belongs to, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct Under {
    pub surface: WlSurface,
    pub x11: Option<X11Surface>,
}

/// For the menus of Wayland apps, which hold the keyboard and the pointer.
impl From<Focus> for Under {
    fn from(focus: Focus) -> Self {
        let surface = focus.wl_surface().map(Cow::into_owned);
        Self {
            surface: surface.expect("only Wayland surfaces have these menus"),
            x11: None,
        }
    }
}

impl IsAlive for Under {
    fn alive(&self) -> bool {
        self.surface.alive()
    }
}

impl WaylandFocus for Under {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.surface))
    }
}

macro_rules! pass_on {
    ($($name:ident: $event:ty,)*) => {
        $(fn $name(&self, seat: &Seat<Knead>, data: &mut Knead, event: $event) {
            PointerTarget::$name(&self.surface, seat, data, event);
        })*
    };
}

impl PointerTarget<Knead> for Under {
    pass_on! {
        enter: &MotionEvent,
        motion: &MotionEvent,
        relative_motion: &RelativeMotionEvent,
        button: &ButtonEvent,
        axis: AxisFrame,
        gesture_swipe_begin: &GestureSwipeBeginEvent,
        gesture_swipe_update: &GestureSwipeUpdateEvent,
        gesture_swipe_end: &GestureSwipeEndEvent,
        gesture_pinch_begin: &GesturePinchBeginEvent,
        gesture_pinch_update: &GesturePinchUpdateEvent,
        gesture_pinch_end: &GesturePinchEndEvent,
        gesture_hold_begin: &GestureHoldBeginEvent,
        gesture_hold_end: &GestureHoldEndEvent,
    }

    fn frame(&self, seat: &Seat<Knead>, data: &mut Knead) {
        PointerTarget::frame(&self.surface, seat, data);
    }

    fn leave(&self, seat: &Seat<Knead>, data: &mut Knead, serial: Serial, time: InputTime) {
        PointerTarget::leave(&self.surface, seat, data, serial, time);
    }
}

macro_rules! pass_touch {
    ($($name:ident: $event:ty,)*) => {
        $(fn $name(&self, seat: &Seat<Knead>, data: &mut Knead, event: $event) {
            TouchTarget::$name(&self.surface, seat, data, event);
        })*
    };
}

impl TouchTarget<Knead> for Under {
    pass_touch! {
        down: &DownEvent,
        up: &UpEvent,
        motion: &TouchMotion,
        frame: FrameMarker,
        cancel: FrameMarker,
        shape: &ShapeEvent,
        orientation: &OrientationEvent,
    }

    fn last_frame(&self, seat: &Seat<Knead>, data: &mut Knead) -> Option<FrameMarker> {
        TouchTarget::last_frame(&self.surface, seat, data)
    }
}

macro_rules! pass_pen {
    ($($name:ident: $event:ty,)*) => {
        $(fn $name(
            &self,
            seat: &Seat<Knead>,
            data: &mut Knead,
            tool: &TabletToolDescriptor,
            event: $event,
        ) {
            TabletToolTarget::$name(&self.surface, seat, data, tool, event);
        })*
    };
}

impl TabletToolTarget<Knead> for Under {
    pass_pen! {
        down: &tool::DownEvent,
        up: &tool::UpEvent,
        motion: &tool::MotionEvent,
        axis: tool::AxisFrame,
        button: &tool::ButtonEvent,
        frame: InputTime,
    }

    fn proximity_in(
        &self,
        seat: &Seat<Knead>,
        data: &mut Knead,
        tool: &TabletToolDescriptor,
        tablet: &Tablet,
        serial: Serial,
    ) {
        TabletToolTarget::proximity_in(&self.surface, seat, data, tool, tablet, serial);
    }

    fn proximity_out(&self, seat: &Seat<Knead>, data: &mut Knead, tool: &TabletToolDescriptor) {
        TabletToolTarget::proximity_out(&self.surface, seat, data, tool);
    }
}

/// What something being dragged is offered as.
pub enum Offer<S: Source> {
    Wayland(WlOfferData<S>),
    X11(XwmOfferData<S>),
}

macro_rules! offer {
    ($self:ident, $inner:ident => $does:expr) => {
        match $self {
            Offer::Wayland($inner) => $does,
            Offer::X11($inner) => $does,
        }
    };
}

impl<S: Source> OfferData for Offer<S> {
    fn disable(&self) {
        offer!(self, o => o.disable());
    }

    fn drop(&self) {
        offer!(self, o => o.drop());
    }

    fn validated(&self) -> bool {
        offer!(self, o => o.validated())
    }
}

impl<S: Source> Offer<S> {
    fn wayland(&mut self) -> Option<&mut WlOfferData<S>> {
        match self {
            Self::Wayland(offer) => Some(offer),
            Self::X11(_) => None,
        }
    }

    fn x11(&mut self) -> Option<&mut XwmOfferData<S>> {
        match self {
            Self::X11(offer) => Some(offer),
            Self::Wayland(_) => None,
        }
    }
}

impl DndFocus<Knead> for Under {
    type OfferData<S>
        = Offer<S>
    where
        S: Source;

    fn enter<S: Source>(
        &self,
        data: &mut Knead,
        display: &DisplayHandle,
        source: Arc<S>,
        seat: &Seat<Knead>,
        at: Point<f64, Logical>,
        serial: &Serial,
    ) -> Option<Offer<S>> {
        match &self.x11 {
            Some(x11) => {
                DndFocus::enter(x11, data, display, source, seat, at, serial).map(Offer::X11)
            }
            None => DndFocus::enter(&self.surface, data, display, source, seat, at, serial)
                .map(Offer::Wayland),
        }
    }

    fn motion<S: Source>(
        &self,
        data: &mut Knead,
        offer: Option<&mut Offer<S>>,
        seat: &Seat<Knead>,
        at: Point<f64, Logical>,
        time: InputTime,
    ) {
        match &self.x11 {
            Some(x11) => {
                DndFocus::motion(x11, data, offer.and_then(Offer::x11), seat, at, time);
            }
            None => {
                let offer = offer.and_then(Offer::wayland);
                DndFocus::motion(&self.surface, data, offer, seat, at, time);
            }
        }
    }

    fn leave<S: Source>(&self, data: &mut Knead, offer: Option<&mut Offer<S>>, seat: &Seat<Knead>) {
        match &self.x11 {
            Some(x11) => DndFocus::leave(x11, data, offer.and_then(Offer::x11), seat),
            None => DndFocus::leave(&self.surface, data, offer.and_then(Offer::wayland), seat),
        }
    }

    fn drop<S: Source>(&self, data: &mut Knead, offer: Option<&mut Offer<S>>, seat: &Seat<Knead>) {
        match &self.x11 {
            Some(x11) => DndFocus::drop(x11, data, offer.and_then(Offer::x11), seat),
            None => DndFocus::drop(&self.surface, data, offer.and_then(Offer::wayland), seat),
        }
    }
}
