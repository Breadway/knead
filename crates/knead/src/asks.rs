//! Smaller things apps ask for: to come to the front, to have every key, and
//! to know when a picture was really on the screen.

use std::time::Duration;

use knead_core::Action;
use smithay::{
    desktop::{
        layer_map_for_output,
        utils::{OutputPresentationFeedback, take_presentation_feedback_surface_tree},
    },
    input::Seat,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Clock, Monotonic, Time},
    wayland::{
        alpha_modifier::AlphaModifierState,
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
        },
        pointer_gestures::PointerGesturesState,
        presentation::{PresentationState, Refresh},
        seat::WaylandFocus,
        security_context::SecurityContextState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
    },
};

use crate::{sandbox::trusted, state::Knead};

/// How long an app has to come to the front after it was asked for.
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Asks {
    activation: XdgActivationState,
    foreign: XdgForeignState,
    keys: KeyboardShortcutsInhibitState,
    _alpha: AlphaModifierState,
    _gestures: PointerGesturesState,
    _presentation: PresentationState,
    _sandboxes: SecurityContextState,
}

impl Asks {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            activation: XdgActivationState::new::<Knead>(display),
            foreign: XdgForeignState::new::<Knead>(display),
            keys: KeyboardShortcutsInhibitState::new::<Knead>(display),
            _alpha: AlphaModifierState::new::<Knead>(display),
            _gestures: PointerGesturesState::new::<Knead>(display),
            _presentation: PresentationState::new::<Knead>(display, libc::CLOCK_MONOTONIC as u32),
            _sandboxes: SecurityContextState::new::<Knead, _>(display, trusted),
        }
    }
}

/// Put on a token that Knead gave out itself.
struct Ours;

impl Knead {
    /// Lets an app come to the front once, because the user chose it.
    pub fn new_token(&mut self) -> String {
        let data = XdgActivationTokenData::default();
        data.user_data.insert_if_missing(|| Ours);
        self.forget_old_tokens();
        let (token, _) = self.asks.activation.create_external_token(data);
        token.as_str().to_owned()
    }

    fn forget_old_tokens(&mut self) {
        let fresh = |_: &_, data: &XdgActivationTokenData| data.timestamp.elapsed() < PATIENCE;
        self.asks.activation.retain_tokens(fresh);
    }

    /// The window that has the keyboard wants shortcuts as well, as a virtual
    /// machine does.
    pub fn keys_are_held(&self) -> bool {
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let Some(surface) = focus.as_ref().and_then(WaylandFocus::wl_surface) else {
            return false;
        };
        let holder = self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface);
        holder.is_some_and(|h| h.is_active())
    }

    /// Whoever wants to know when this frame is on the screen.
    fn curious(&self) -> OutputPresentationFeedback {
        let mut curious = OutputPresentationFeedback::new(&self.output);
        let here = |_: &_, _: &_| Some(self.output.clone());
        let kind = |_: &_, _: &_| Kind::empty();
        if self.locked() {
            if let Some(surface) = self.lock_surface() {
                take_presentation_feedback_surface_tree(&surface, &mut curious, here, kind);
            }
            return curious;
        }
        for placed in self.world.visible() {
            if let Some(window) = self.windows.get(&placed.id) {
                window.take_presentation_feedback(&mut curious, here, kind);
            }
        }
        for layer in layer_map_for_output(&self.output).layers() {
            layer.take_presentation_feedback(&mut curious, here, kind);
        }
        curious
    }

    /// A frame was made. On a real screen its answer says when it was seen.
    pub fn frame_made(&mut self, drawn: bool) {
        let mut curious = self.curious();
        if drawn && self.gfx.draws_pointer() {
            if let Some(mut lost) = self.frames.curious.replace(curious) {
                lost.discarded();
            }
        } else {
            let now = Clock::<Monotonic>::new().now();
            curious.presented(now, self.refresh(), 0, Kind::empty());
        }
    }

    pub fn frame_seen(&mut self, when: Option<Duration>, number: u32) {
        let Some(mut curious) = self.frames.curious.take() else {
            return;
        };
        let (when, kind) = match when {
            Some(when) => (
                Time::<Monotonic>::from(when),
                Kind::Vsync | Kind::HwClock | Kind::HwCompletion,
            ),
            None => (Clock::<Monotonic>::new().now(), Kind::Vsync),
        };
        curious.presented(when, self.refresh(), number.into(), kind);
    }

    fn refresh(&mut self) -> Refresh {
        let main = self.output.name();
        let rate = self.gfx.mode(&main).refresh.max(1);
        let each = Duration::from_secs_f64(1000.0 / f64::from(rate));
        if self.gfx.screen().is_some_and(|s| s.varies(&main)) {
            Refresh::variable(each)
        } else {
            Refresh::fixed(each)
        }
    }
}

impl XdgActivationHandler for Knead {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.asks.activation
    }

    /// Only the app that is being used can pass the keyboard on.
    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.forget_old_tokens();
        let Some((serial, seat)) = data.serial else {
            return false;
        };
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return false;
        };
        let since = |enter: Option<_>| enter.is_some_and(|enter| serial.is_no_older_than(&enter));
        since(seat.get_keyboard().and_then(|k| k.last_enter()))
            || since(seat.get_pointer().and_then(|p| p.last_enter()))
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.asks.activation.remove_token(&token);
        if data.timestamp.elapsed() >= PATIENCE || self.locked() {
            return;
        }
        // One that is still opening comes to the front by itself.
        if let Some(window) = self.id_of(&surface) {
            let _ = self.act(&Action::Show { window });
        }
    }
}

impl XdgForeignHandler for Knead {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.asks.foreign
    }
}

impl KeyboardShortcutsInhibitHandler for Knead {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.asks.keys
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}
