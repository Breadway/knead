//! Typing by other means than the keyboard: input methods, for languages with
//! more letters than keys, and programs that press keys themselves.

use smithay::{
    backend::input::{Event, InputEvent, KeyboardKeyEvent},
    desktop::{PopupKind, PopupManager},
    input::keyboard::{FilterResult, KeymapFile},
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
            ContentHint, ContentPurpose,
        },
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        input_method::{
            InputMethodHandler, InputMethodManagerState, InputMethodSeat, PopupSurface,
        },
        text_input::{TextInputActivation, TextInputManagerState},
        virtual_keyboard::{
            VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler,
            VirtualKeyboardManagerState, VirtualKeyboardSpecialEvent,
        },
        virtual_pointer::{
            VirtualPointerBackend, VirtualPointerHandler, VirtualPointerManagerState,
        },
    },
};
use tracing::warn;

use crate::{sandbox::trusted, state::Knead};

pub struct Typing {
    _text: TextInputManagerState,
    _methods: InputMethodManagerState,
    _keyboards: VirtualKeyboardManagerState,
    _pointers: VirtualPointerManagerState,
    /// The real keyboard's layout, while a program uses one of its own.
    own_keys: Option<KeymapFile>,
}

impl Typing {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _text: TextInputManagerState::new::<Knead>(display),
            _methods: InputMethodManagerState::new::<Knead, _>(display, trusted),
            _keyboards: VirtualKeyboardManagerState::new::<Knead, _>(display, trusted),
            _pointers: VirtualPointerManagerState::new::<Knead, _>(display, trusted),
            own_keys: None,
        }
    }
}

impl Knead {
    /// The settings chose a new layout, so there is none to go back to.
    pub fn forget_keys(&mut self) {
        self.typing.own_keys = None;
    }

    /// The real keyboard is used again.
    pub fn use_own_keys(&mut self) {
        if let Some(keys) = self.typing.own_keys.take() {
            self.use_keys(keys);
        }
    }

    fn use_keys(&mut self, keys: KeymapFile) {
        if let Some(keyboard) = self.seat.get_keyboard()
            && let Err(error) = keyboard.set_keymap_from_keymap_file(self, keys)
        {
            warn!("a program's keyboard layout: {error}");
        }
    }

    fn borrow_keys(&mut self, device: &VirtualKeyboardDevice) {
        let (Some(keys), Some(keyboard)) = (device.keymap(), self.seat.get_keyboard()) else {
            return;
        };
        let now = keyboard.keymap_file();
        if now.id() != keys.id() {
            self.typing.own_keys.get_or_insert(now);
            self.use_keys(keys);
        }
    }

    /// Below the text being typed, or above it where there is no room.
    pub fn place_choices(&mut self, popup: &PopupSurface) {
        let Some(parent) = popup.get_parent().map(|p| p.surface.clone()) else {
            return;
        };
        let place = self.on_screen_of(&parent, |state| {
            let window = state.id_of(&parent).and_then(|id| {
                let border = state.border_of(id);
                let rect = state.world.target(id)?.inset(border);
                let inner = state.windows.get(&id)?.geometry().loc;
                Some((rect.x - f64::from(inner.x), rect.y - f64::from(inner.y)))
            });
            let layer = state.layer_origin(&parent);
            let layer = layer.map(|p| (f64::from(p.x), f64::from(p.y)));
            let size = smithay::desktop::utils::bbox_from_surface_tree(popup.wl_surface(), (0, 0));
            let (screen, text) = (state.screen_size(), popup.text_input_rectangle());
            let (x, y) = window.or(layer)?;
            let from = (f64::from(text.loc.x), f64::from(text.loc.y));
            let choices = (f64::from(size.size.w), f64::from(size.size.h));
            let line = f64::from(text.size.h);
            Some(beside(from, line, choices, (x, y), (screen.w, screen.h)))
        });
        if let Some(Some((x, y))) = place {
            popup.set_location((x.round() as i32, y.round() as i32).into());
        }
    }
}

/// Where a list of choices goes, measured like the text at `from`, for a window
/// whose corner is at `window`.
fn beside(
    from: (f64, f64),
    line: f64,
    (w, h): (f64, f64),
    window: (f64, f64),
    screen: (f64, f64),
) -> (f64, f64) {
    let left = (screen.0 - w - window.0).min(from.0).max(-window.0);
    let below = from.1 + line;
    let fits = window.1 + below + h <= screen.1;
    let above = from.1 - h;
    let top = if fits || window.1 + above < 0.0 {
        below
    } else {
        above
    };
    (left, top)
}

impl VirtualPointerHandler for Knead {
    fn process_virtual_pointer_event(&mut self, event: InputEvent<VirtualPointerBackend>) {
        if !self.paused() {
            self.input(event);
        }
    }
}

impl TextInputActivation for Knead {
    fn activated(&mut self, _: Option<(ContentHint, ContentPurpose)>) {
        self.text_changed(self.by_hand());
    }

    fn deactivated(&mut self) {
        self.text_changed(false);
    }
}

impl InputMethodHandler for Knead {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.place_choices(&surface);
        let _ = self.popups.track_popup(PopupKind::from(surface));
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|p| p.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
            self.on_screen_of(&parent, Self::queue_redraw);
        }
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        self.place_choices(&surface);
        if let Some(parent) = surface.get_parent() {
            self.on_screen_of(&parent.surface.clone(), Self::queue_redraw);
        }
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let window = self.id_of(parent).and_then(|id| self.windows.get(&id));
        window.map(|w| w.geometry()).unwrap_or_default()
    }
}

impl VirtualKeyboardHandler for Knead {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if self.paused() {
            return;
        }
        self.someone_is_here(&event);
        match event {
            InputEvent::Keyboard { event } => {
                let device = event.device();
                self.borrow_keys(&device);
                let (code, pressed) = (event.key_code(), event.state());
                let (serial, time) = (SERIAL_COUNTER.next_serial(), event.time());
                // An input method gives back the keys it has no use for. They
                // must not go to it again.
                let method = self.seat.input_method().keyboard_grab_client();
                let theirs = method.is_some_and(|m| Some(m) == device.client());
                let source = device.source();
                if theirs {
                    let sent = keyboard.input_intercept(source, self, code, pressed, |_, _, _| ());
                    // It took the key from us, so we may count it as held.
                    let changed = sent.is_none_or(|((), changed)| changed);
                    keyboard
                        .input_forward_bypassing_grab(self, code, pressed, serial, time, changed);
                } else {
                    keyboard.input_from_source::<(), _>(
                        source,
                        self,
                        code,
                        pressed,
                        serial,
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                self.borrow_keys(&device);
                keyboard.with_xkb_state(self, |mut keys| {
                    keys.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group);
                });
            }
            InputEvent::DeviceRemoved { .. } => self.use_own_keys(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::beside;

    #[test]
    fn choices_stay_on_the_screen() {
        let (list, screen) = ((200.0, 100.0), (1920.0, 1200.0));
        let place = |from, window| beside(from, 20.0, list, window, screen);
        assert_eq!(place((50.0, 60.0), (10.0, 10.0)), (50.0, 80.0), "below");
        assert_eq!(place((50.0, 1100.0), (10.0, 10.0)), (50.0, 1000.0), "above");
        assert_eq!(
            place((900.0, 60.0), (1000.0, 10.0)),
            (720.0, 80.0),
            "to the left"
        );
    }
}
