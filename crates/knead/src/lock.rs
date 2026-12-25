//! The session lock. A locker app such as breadlock draws the screen and
//! checks the password. Knead makes sure nothing else is shown or reached
//! until the locker says so, even if the locker crashes.

use std::time::{Duration, Instant};

use knead_render::{Item, Window};
use smithay::{
    reexports::{
        calloop::timer::TimeoutAction,
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{
            Resource,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    utils::Rectangle,
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
use tracing::{info, warn};

use crate::state::Knead;

/// Render key for the lock screen, clear of windows and layers.
const KEY: u64 = 1 << 50;

#[derive(Default)]
pub struct Lock {
    /// Set until a locker that proved itself unlocks. Nothing else clears it.
    locked: bool,
    owner: Option<ExtSessionLockV1>,
    /// Told that the screen is locked once it really is.
    waiting: Option<SessionLocker>,
    surface: Option<LockSurface>,
    /// When a locker was last started.
    started: Option<Instant>,
    restarting: bool,
}

impl SessionLockHandler for Knead {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock_manager
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        let taken = self.lock.owner.as_ref().is_some_and(Resource::is_alive);
        if self.lock.locked && taken {
            // Dropping it tells the second locker that it lost.
            return;
        }
        info!("locked");
        self.lock.locked = true;
        self.lock.owner = Some(confirmation.ext_session_lock().clone());
        self.lock.surface = None;
        self.lock.waiting = Some(confirmation);
        self.stop_repeat();
        self.end_hint();
        self.held.mouse = None;
        self.world.drag_end();
        self.broadcast("dismiss", &serde_json::Value::Null);
        self.drop_grabs();
        self.refocus();
        self.repoint();
        self.queue_redraw();
    }

    fn unlock(&mut self) {
        info!("unlocked");
        self.lock = Lock::default();
        self.refocus();
        self.repoint();
        self.changed();
    }

    fn new_surface(&mut self, surface: LockSurface, _: WlOutput) {
        if self.lock.owner.as_ref() != Some(surface.ext_session_lock()) {
            return;
        }
        let size = self.screen_size().to_i32_round::<i32>();
        surface.with_pending_state(|state| {
            state.size = Some((size.w.max(1) as u32, size.h.max(1) as u32).into());
        });
        self.output.enter(surface.wl_surface());
        self.lock.surface = Some(surface);
        self.refocus();
        self.repoint();
    }

    /// The locker gave up before the screen was locked.
    fn lock_destroyed(&mut self, lock: &ExtSessionLockV1) {
        if self.lock.owner.as_ref() == Some(lock) {
            self.unlock();
        }
    }
}

impl Knead {
    pub fn locked(&self) -> bool {
        self.lock.locked
    }

    pub fn lock_surface(&self) -> Option<WlSurface> {
        let surface = self.lock.surface.as_ref().filter(|s| s.alive())?;
        Some(surface.wl_surface().clone())
    }

    pub fn resize_lock(&self) {
        if let Some(surface) = &self.lock.surface {
            let size = self.screen_size().to_i32_round::<i32>();
            surface.with_pending_state(|state| {
                state.size = Some((size.w.max(1) as u32, size.h.max(1) as u32).into());
            });
            surface.send_configure();
        }
    }

    /// Only the lock screen, or nothing at all until there is one.
    pub fn lock_scene(&self) -> Vec<Item> {
        let size = self.screen_size();
        self.lock_surface()
            .map(|surface| {
                Item::Window(Window {
                    key: KEY,
                    surface: Some(surface),
                    rect: Rectangle::from_size(size),
                    geometry: Rectangle::from_size(size.to_i32_round()),
                    stretch: false,
                    alpha: 1.0,
                    border: None,
                    lifted: false,
                    frame_scale: 1.0,
                    blur: false,
                })
            })
            .into_iter()
            .collect()
    }

    /// The last frame showed nothing but the lock.
    pub fn lock_shown(&mut self) {
        if let Some(waiting) = self.lock.waiting.take() {
            waiting.lock();
        }
    }

    /// Start the locker, unless one is already there.
    pub fn start_locker(&mut self) {
        if self.lock.owner.as_ref().is_some_and(Resource::is_alive) {
            return;
        }
        self.lock.started = Some(Instant::now());
        let locker = std::env::var("KNEAD_LOCKER").unwrap_or_else(|_| "breadlock".into());
        self.spawn(&["sh".into(), "-c".into(), locker]);
    }

    /// If the locker died, the screen stays locked and it is started again.
    pub fn check_locker(&mut self) {
        let gone = self.lock.owner.as_ref().is_some_and(|o| !o.is_alive());
        if !self.lock.locked || !gone || self.lock.restarting {
            return;
        }
        warn!("the lock screen went away, so it is being started again");
        self.lock.surface = None;
        self.lock.restarting = true;
        self.queue_redraw();
        self.refocus();
        let recent = self
            .lock
            .started
            .is_some_and(|t| t.elapsed() < Duration::from_secs(10));
        let wait = Duration::from_millis(if recent { 2000 } else { 100 });
        self.timer(wait, |state| {
            state.lock.restarting = false;
            if state.lock.locked {
                state.lock.owner = None;
                state.start_locker();
            }
            TimeoutAction::Drop
        });
    }
}
