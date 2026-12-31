//! The session lock. A locker app such as breadlock draws the screen and
//! checks the password. Knead makes sure nothing else is shown or reached
//! until the locker says so, even if the locker crashes.

use std::time::{Duration, Instant};

use knead_core::{
    spring::{Spring, SpringConfig},
    tree::Side,
};
use knead_render::{Align, Item, Label, Panel, Window};
use smithay::{
    output::Output,
    reexports::{
        calloop::timer::TimeoutAction,
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{
            Resource,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Rectangle, Size},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
use tracing::{info, warn};

use crate::state::Knead;

/// Render key for the lock screen, clear of windows and layers.
const KEY: u64 = 1 << 50;
/// Locking never waits longer than this for the animation.
const LATEST: Duration = Duration::from_millis(900);
/// The middle of the bar's clock, from the middle of the screen.
const BAR_CLOCK: f64 = -54.0;

#[derive(Default)]
pub struct Lock {
    /// Set until a locker that proved itself unlocks. Nothing else clears it.
    locked: bool,
    owner: Option<ExtSessionLockV1>,
    /// Told that the screen is locked once it really is.
    waiting: Option<SessionLocker>,
    pub surface: Option<LockSurface>,
    /// When a locker was last started.
    started: Option<Instant>,
    restarting: bool,
    /// How far the desktop is covered, while that is changing.
    shade: Option<Spring>,
    clock: String,
}

impl Lock {
    pub fn animating(&self) -> bool {
        self.shade.is_some()
    }

    pub fn step(&mut self, spring: SpringConfig, dt: f64) {
        if let Some(shade) = &mut self.shade {
            shade.step(spring, dt);
            if shade.settled() {
                self.shade = None;
            }
        }
    }

    fn cover(&mut self, target: f64) {
        let from = self.shade.map_or(1.0 - target, |s| s.value);
        let mut shade = Spring::at(from, 0.002);
        shade.target = target;
        self.shade = Some(shade);
        self.clock = time_now();
    }
}

fn time_now() -> String {
    // SAFETY: both functions only write to the values passed to them, and all
    // zeros is a valid `tm`.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::zeroed::<libc::tm>();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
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
        self.leave_desk();
        // Never for a locker that was started again: that would uncover the
        // desktop.
        if !self.lock.locked {
            self.lock.cover(1.0);
            self.timer(LATEST, |state| {
                state.finish_locking();
                TimeoutAction::Drop
            });
        }
        self.hide_keys();
        self.lock.locked = true;
        self.remember_lock();
        self.pause_desks();
        self.lock.owner = Some(confirmation.ext_session_lock().clone());
        self.drop_lock_surfaces();
        self.lock.waiting = Some(confirmation);
        self.stop_repeat();
        self.end_hint();
        self.held.mouse = None;
        self.world.drag_end();
        self.broadcast("dismiss", &serde_json::Value::Null);
        self.drop_grabs();
        self.refocus();
        self.repoint();
        self.on_each(|state| {
            state.frames.covered = false;
            state.queue_redraw();
        });
    }

    fn unlock(&mut self) {
        info!("unlocked");
        let shade = self.lock.shade;
        self.drop_lock_surfaces();
        self.lock = Lock {
            shade,
            ..Lock::default()
        };
        self.remember_lock();
        self.pause_desks();
        self.lock.cover(0.0);
        self.hide_keys();
        self.refocus();
        self.repoint();
        self.on_each(Self::changed);
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if self.lock.owner.as_ref() != Some(surface.ext_session_lock()) {
            return;
        }
        let output = Output::from_resource(&output).map(|o| o.name());
        let name = output.unwrap_or_else(|| self.output.name());
        self.on(&name, |state| {
            let size = state.screen_size().to_i32_round::<i32>();
            surface.with_pending_state(|state| {
                state.size = Some((size.w.max(1) as u32, size.h.max(1) as u32).into());
            });
            state.output.enter(surface.wl_surface());
            state.lock.surface = Some(surface);
            state.tell_scale();
            state.refocus();
            state.repoint();
        });
    }

    /// The locker gave up before the screen was locked.
    fn lock_destroyed(&mut self, lock: &ExtSessionLockV1) {
        if self.lock.owner.as_ref() == Some(lock) {
            self.unlock();
        }
    }
}

impl Knead {
    fn drop_lock_surfaces(&mut self) {
        self.lock.surface = None;
        for monitor in &mut self.others {
            monitor.lock_surface = None;
        }
    }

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

    /// In case nothing is being drawn, or only slowly.
    fn finish_locking(&mut self) {
        if self.lock.locked && self.lock.waiting.is_some() {
            self.lock.shade = None;
            // A frame on its way out is followed by one that shows the lock.
            let busy = self.gfx.screen().is_some_and(|s| s.busy());
            self.on_each(Self::redraw);
            if !busy {
                self.lock_shown();
            }
        }
    }

    /// The desktop on its way behind the lock screen, or back.
    pub fn half_locked_scene(&self) -> Vec<Item> {
        let covered = self.lock.shade.map_or(1.0, |s| s.value).clamp(0.0, 1.0);
        let size = self.screen_size();
        let look = &self.world.look;
        let mut items = self.lock_scene();
        if !self.locked() {
            // The locker has gone, so this is its last picture.
            items.push(Self::lock_window(None, size));
        }
        for item in &mut items {
            if let Item::Window(window) = item {
                window.alpha = ((covered - 0.6) / 0.4).clamp(0.0, 1.0) as f32;
            }
        }
        let along = |from: f64, to: f64| from + (to - from) * covered;
        let theme = &look.theme;
        let (clock_at, clock_size) = (theme.lock_clock_at, theme.lock_clock_size);
        let mut from = self.world.bar_middle();
        if matches!(look.bar_side, Side::Top | Side::Bottom) {
            from.x += BAR_CLOCK;
        }
        items.push(Item::Label(Label {
            key: ("lock clock", 0),
            text: self.lock.clock.clone(),
            at: (
                along(from.x, size.w / 2.0),
                along(from.y, size.h * clock_at),
            )
                .into(),
            align: Align::Centre,
            size: clock_size,
            spacing: theme.lock_clock_spacing,
            width: theme.lock_clock_width,
            scale: along(theme.text_clock / clock_size, 1.0),
            colour: look.text,
            alpha: (covered * 5.0).min(1.0) as f32,
        }));
        items.push(Item::Panel(Panel {
            key: ("lock shade", 0),
            rect: Rectangle::from_size(size),
            radius: 0.0,
            colour: look.panel,
            alpha: (covered * 1.4).min(1.0) as f32,
            border: None,
            join: None,
        }));
        items.extend(self.scene());
        items
    }

    /// Only the lock screen, or nothing at all until there is one.
    pub fn lock_scene(&self) -> Vec<Item> {
        let size = self.screen_size();
        self.lock_surface()
            .map(|surface| Self::lock_window(Some(surface), size))
            .into_iter()
            .collect()
    }

    fn lock_window(surface: Option<WlSurface>, size: Size<f64, Logical>) -> Item {
        Item::Window(Window {
            key: KEY,
            surface,
            rect: Rectangle::from_size(size),
            geometry: Rectangle::from_size(size.to_i32_round()),
            stretch: false,
            alpha: 1.0,
            border: None,
            lifted: false,
            frame_scale: 1.0,
            opacity: 1.0,
            rounding: None,
            shadow: true,
            blur: false,
        })
    }

    /// The last frame showed nothing but the lock.
    pub fn lock_shown(&mut self) {
        if let Some(waiting) = self.lock.waiting.take() {
            waiting.lock();
        }
    }

    /// The lock is on the screen, and nothing else is.
    pub fn lock_is_up(&self) -> bool {
        self.lock.locked && self.lock.waiting.is_none() && self.lock_surface().is_some()
    }

    /// Show nothing until there is a locker again, and keep trying.
    pub fn lock_after_crash(&mut self) {
        self.lock.locked = true;
        self.remember_lock();
        self.refocus();
        self.on_each(Self::queue_redraw);
        self.start_locker();
        self.timer(Duration::from_secs(5), |state| {
            if !state.lock.locked || state.lock.owner.is_some() {
                return TimeoutAction::Drop;
            }
            state.start_locker();
            TimeoutAction::ToDuration(Duration::from_secs(5))
        });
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
        self.drop_lock_surfaces();
        self.lock.restarting = true;
        self.on_each(Self::queue_redraw);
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
