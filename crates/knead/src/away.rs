//! Notices when nobody is using the computer, and turns the screens off when
//! asked to. Programs such as hypridle decide when.

use smithay::{
    backend::input::{InputBackend, InputEvent},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
    },
};

use crate::state::Knead;

pub struct Away {
    notifier: IdleNotifierState<Knead>,
    _inhibit: IdleInhibitManagerState,
    /// Surfaces that want the screen to stay on, such as a playing film.
    awake: Vec<WlSurface>,
    dark: bool,
}

impl Away {
    pub fn new(
        display: &smithay::reexports::wayland_server::DisplayHandle,
        handle: &smithay::reexports::calloop::LoopHandle<'static, Knead>,
    ) -> Self {
        Self {
            notifier: IdleNotifierState::new(display, handle.clone()),
            _inhibit: IdleInhibitManagerState::new::<Knead>(display),
            awake: Vec::new(),
            dark: false,
        }
    }
}

impl Knead {
    /// Somebody touched something.
    pub fn someone_is_here<B: InputBackend>(&mut self, event: &InputEvent<B>) {
        if matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            return;
        }
        self.away.notifier.notify_activity(&self.seat);
        if self.away.dark {
            self.power_screens(true);
        }
    }

    /// Returns false in a window, where the screens are not ours.
    pub fn power_screens(&mut self, on: bool) -> bool {
        let Some(screen) = self.gfx.screen() else {
            return false;
        };
        if self.away.dark != on {
            return true;
        }
        screen.set_dark(!on);
        self.away.dark = !on;
        if on {
            self.on_each(|state| {
                state.frames.queued = false;
                state.queue_redraw();
            });
        }
        true
    }

    fn check_awake(&mut self) {
        self.away.awake.retain(Resource::is_alive);
        let awake = !self.away.awake.is_empty();
        self.away.notifier.set_is_inhibited(awake);
    }
}

impl IdleNotifierHandler for Knead {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.away.notifier
    }
}

impl IdleInhibitHandler for Knead {
    fn inhibit(&mut self, surface: WlSurface) {
        self.away.awake.push(surface);
        self.check_awake();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.away.awake.retain(|s| *s != surface);
        self.check_awake();
    }
}
