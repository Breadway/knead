//! Runs Knead on a console of its own: the login session, the screen, and
//! the keyboard, mouse and touchpad.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use knead_core::config::Inputs;
use knead_render::{Display, Found, Plan, Screen};
use smithay::{
    backend::{
        drm::{DrmEvent, DrmEventTime as Time},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    input::tablet::{TabletDescriptor, TabletSeatTrait},
    output::Output,
    reexports::{
        calloop::LoopHandle,
        drm::control::crtc,
        input::{ClickMethod, Device, DeviceCapability, Libinput},
        rustix::fs::OFlags,
    },
};
use tracing::{info, warn};

use crate::state::Knead;

/// Ctrl+Alt+F1 arrives as this key, F2 as the next, and so on.
const FIRST_CONSOLE: u32 = 0x1008_FE01;

pub struct Tty {
    session: LibSeatSession,
    libinput: Libinput,
    pub devices: Vec<Device>,
    pub inputs: Inputs,
}

/// The number of the console a key asks for.
pub fn console(key: u32) -> Option<i32> {
    let n = key.checked_sub(FIRST_CONSOLE)?;
    (n < 12).then_some(n as i32 + 1)
}

impl Tty {
    pub fn open(
        handle: &LoopHandle<'static, Knead>,
        plans: impl FnOnce(&[Found]) -> Vec<Plan>,
    ) -> Result<(Self, Display, Output)> {
        let (mut session, notifier) = LibSeatSession::new()
            .map_err(|e| anyhow!("{e}"))
            .context("this needs a console of its own: press Ctrl+Alt+F3 and log in there")?;
        let seat = session.seat();
        let card = primary_gpu(&seat)?
            .or_else(|| all_gpus(&seat).ok()?.into_iter().next())
            .context("no graphics card was found")?;
        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
        let fd = session
            .open(&card, flags)
            .map_err(|e| anyhow!("{e}"))
            .with_context(|| format!("could not open {}", card.display()))?;
        let (screen, frames) = Screen::open(fd, plans)?;
        let main = screen.pictures().into_iter().next();
        let output = screen.output(&main.context("no screen is on")?);

        let cards = UdevBackend::new(&seat)?;
        handle
            .insert_source(cards, |event, _, state| {
                state.watch.woke(crate::slow::Why::Device);
                if let UdevEvent::Changed { .. } = event {
                    state.use_monitors();
                }
            })
            .map_err(|e| anyhow!("{e}"))?;

        let interface = LibinputSessionInterface::from(session.clone());
        let mut libinput = Libinput::new_with_udev(interface);
        libinput
            .udev_assign_seat(&seat)
            .map_err(|()| anyhow!("could not read the keyboard and mouse"))?;
        let keys = LibinputInputBackend::new(libinput.clone());

        handle
            .insert_source(frames, |event, about, state| match event {
                DrmEvent::VBlank(crtc) => {
                    state.watch.woke(crate::slow::Why::Screen);
                    let when = about.as_ref().and_then(|a| match a.time {
                        Time::Monotonic(when) => Some(when),
                        Time::Realtime(_) => None,
                    });
                    let number = about.as_ref().map_or(0, |a| a.sequence);
                    state.presented(crtc, when, number);
                }
                DrmEvent::Error(error) => warn!("screen: {error}"),
            })
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(notifier, |event, (), state| {
                state.watch.woke(crate::slow::Why::Session);
                match event {
                    SessionEvent::PauseSession => state.console_left(),
                    SessionEvent::ActivateSession => state.console_back(),
                }
            })
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(keys, |event, (), state| {
                state.watch.woke(crate::slow::Why::Input);
                state.device_event(event);
            })
            .map_err(|e| anyhow!("{e}"))?;
        let tty = Self {
            session,
            libinput,
            devices: Vec::new(),
            inputs: Inputs::default(),
        };
        Ok((tty, Display::Screen(Box::new(screen)), output))
    }
}

/// Settings a device does not have are left alone.
fn set_up(device: &mut Device, inputs: &Inputs) {
    if device.config_tap_finger_count() > 0 {
        let _ = device.config_tap_set_enabled(inputs.tap);
        let _ = device.config_tap_set_drag_enabled(inputs.tap);
    }
    if device.config_scroll_has_natural_scroll() {
        // A mouse wheel keeps its usual direction.
        let touchpad = device.config_tap_finger_count() > 0;
        let _ = device.config_scroll_set_natural_scroll_enabled(inputs.natural_scroll && touchpad);
    }
    if device.config_accel_is_available() {
        let _ = device.config_accel_set_speed(inputs.sensitivity);
    }
    if device.config_dwt_is_available() {
        let _ = device.config_dwt_set_enabled(inputs.quiet_typing);
    }
    let click = if inputs.click_corners {
        ClickMethod::ButtonAreas
    } else {
        ClickMethod::Clickfinger
    };
    if device.config_click_methods().contains(&click) {
        let _ = device.config_click_set_method(click);
    }
}

impl Knead {
    fn device_event(&mut self, event: InputEvent<LibinputInputBackend>) {
        if let Some(tty) = &mut self.tty {
            match &event {
                InputEvent::DeviceAdded { device } => {
                    let mut device = device.clone();
                    set_up(&mut device, &tty.inputs);
                    if device.has_capability(DeviceCapability::Touch) {
                        self.touch.screen = device.output_name().map(|n| n.to_string());
                        if self.seat.get_touch().is_none() {
                            self.seat.add_touch();
                        }
                    }
                    if device.has_capability(DeviceCapability::TabletTool) {
                        // Only those that are also a screen are ever calibrated.
                        self.pen.on_screen = device.config_calibration_has_matrix();
                        let about = TabletDescriptor::from(&device);
                        let pens = self.seat.tablet_seat();
                        pens.add_wp_tablet(&self.display, &about);
                    }
                    tty.devices.push(device);
                }
                InputEvent::DeviceRemoved { device } => {
                    tty.devices.retain(|d| d != device);
                    if device.has_capability(DeviceCapability::TabletTool) {
                        let about = TabletDescriptor::from(device);
                        self.seat.tablet_seat().remove_tablet(&about);
                    }
                    let touch = |d: &Device| d.has_capability(DeviceCapability::Touch);
                    if touch(device) && !tty.devices.iter().any(touch) {
                        self.seat.remove_touch();
                    }
                }
                _ => {}
            }
        }
        if let InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. } = event {
            self.check_turning();
        }
        self.input(event);
    }

    /// Use new settings on every device there is.
    pub fn use_inputs(&mut self, inputs: Inputs) {
        let Some(tty) = &mut self.tty else {
            return;
        };
        if tty.inputs == inputs {
            return;
        }
        for device in &mut tty.devices {
            set_up(device, &inputs);
        }
        tty.inputs = inputs.clone();
        self.forget_keys();
        let keys = smithay::input::keyboard::XkbConfig {
            layout: &inputs.layout,
            variant: &inputs.variant,
            options: (!inputs.options.is_empty()).then(|| inputs.options.clone()),
            ..Default::default()
        };
        if let Some(keyboard) = self.seat.get_keyboard()
            && let Err(error) = keyboard.set_xkb_config(self, keys)
        {
            warn!("keyboard layout {}: {error}", inputs.layout);
        }
        self.read_faces();
    }

    /// Show the caps lock light, and the others.
    pub fn show_lights(&mut self, lights: smithay::input::keyboard::LedState) {
        for device in self.tty.iter_mut().flat_map(|t| &mut t.devices) {
            if device.has_capability(DeviceCapability::Keyboard) {
                device.led_update(lights.into());
            }
        }
    }

    pub fn go_to_console(&mut self, n: i32) {
        if let Some(tty) = &mut self.tty
            && let Err(error) = tty.session.change_vt(n)
        {
            warn!("could not switch to console {n}: {error}");
        }
    }

    fn console_left(&mut self) {
        info!("another console has the screen");
        self.stop_repeat();
        self.end_hint();
        if let Some(tty) = &self.tty {
            tty.libinput.suspend();
        }
        if let Some(screen) = self.gfx.screen() {
            screen.pause();
        }
    }

    fn console_back(&mut self) {
        info!("back on the screen");
        if let Some(tty) = &mut self.tty
            && tty.libinput.resume().is_err()
        {
            warn!("the keyboard and mouse did not come back");
        }
        if let Some(screen) = self.gfx.screen()
            && let Err(error) = screen.resume()
        {
            warn!("the screen did not come back: {error:#}");
        }
        // Screens may have come or gone in the meantime.
        self.use_monitors();
        self.on_each(|state| {
            state.frames.queued = false;
            state.queue_redraw();
        });
    }

    /// The last frame is on the screen, so the next one can be drawn.
    fn presented(&mut self, crtc: crtc::Handle, when: Option<Duration>, number: u32) {
        let Some(main) = self.gfx.screen().and_then(|s| s.presented(crtc)) else {
            return;
        };
        self.on(&main, |state| {
            state.frame_seen(when, number);
            let behind = state.gfx.screen().is_some_and(|s| s.behind(&main));
            if state.frames.queued || behind {
                state.redraw();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consoles_are_read() {
        assert_eq!(console(FIRST_CONSOLE + 2), Some(3));
        assert_eq!(console(FIRST_CONSOLE + 12), None);
        assert_eq!(console(0x61), None);
    }
}
