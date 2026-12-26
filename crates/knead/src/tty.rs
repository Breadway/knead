//! Runs Knead on a console of its own: the login session, the screen, and
//! the keyboard, mouse and touchpad.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use knead_core::config::Inputs;
use knead_render::{Display, Screen, WantedMode};
use smithay::{
    backend::{
        drm::DrmEvent,
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{all_gpus, primary_gpu},
    },
    output::Output,
    reexports::{
        calloop::LoopHandle,
        input::{Device, DeviceCapability, Libinput},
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
    devices: Vec<Device>,
    inputs: Inputs,
}

/// The number of the console a key asks for.
pub fn console(key: u32) -> Option<i32> {
    let n = key.checked_sub(FIRST_CONSOLE)?;
    (n < 12).then_some(n as i32 + 1)
}

impl Tty {
    pub fn open(
        handle: &LoopHandle<'static, Knead>,
        wanted: impl FnOnce(&str) -> (Option<WantedMode>, f64),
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
        let (screen, output, frames) = Screen::open(fd, wanted)?;

        let interface = LibinputSessionInterface::from(session.clone());
        let mut libinput = Libinput::new_with_udev(interface);
        libinput
            .udev_assign_seat(&seat)
            .map_err(|()| anyhow!("could not read the keyboard and mouse"))?;
        let keys = LibinputInputBackend::new(libinput.clone());

        handle
            .insert_source(frames, |event, _, state| match event {
                DrmEvent::VBlank(_) => state.presented(),
                DrmEvent::Error(error) => warn!("screen: {error}"),
            })
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(notifier, |event, (), state| match event {
                SessionEvent::PauseSession => state.console_left(),
                SessionEvent::ActivateSession => state.console_back(),
            })
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(keys, |event, (), state| state.device_event(event))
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
        let _ = device.config_dwt_set_enabled(true);
    }
}

impl Knead {
    fn device_event(&mut self, event: InputEvent<LibinputInputBackend>) {
        if let Some(tty) = &mut self.tty {
            match &event {
                InputEvent::DeviceAdded { device } => {
                    let mut device = device.clone();
                    set_up(&mut device, &tty.inputs);
                    tty.devices.push(device);
                }
                InputEvent::DeviceRemoved { device } => tty.devices.retain(|d| d != device),
                _ => {}
            }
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
        self.redraw_queued = false;
        self.queue_redraw();
    }

    /// The last frame is on the screen, so the next one can be drawn.
    fn presented(&mut self) {
        if let Some(screen) = self.gfx.screen() {
            screen.presented();
        }
        if self.redraw_queued {
            self.redraw();
        }
    }
}

/// What `monitors.json` says about a screen: its mode, and its scale.
/// Nothing if the file cannot be read, as while it is being written.
pub fn monitor(file: Option<&Path>, name: &str) -> Option<(Option<WantedMode>, f64)> {
    let all: serde_json::Value = serde_json::from_slice(&std::fs::read(file?).ok()?).ok()?;
    let entry = || {
        let found = all["monitors"].as_array()?;
        let entry = found.iter().find(|m| m["output"] == name)?;
        let scale = match &entry["scale"] {
            serde_json::Value::String(text) => text.parse().ok(),
            other => other.as_f64(),
        };
        let mode = entry["mode"].as_str().and_then(mode);
        Some((mode, scale.unwrap_or(1.0f64).clamp(0.5, 4.0)))
    };
    Some(entry().unwrap_or((None, 1.0)))
}

/// Reads `1920x1200@60`.
fn mode(text: &str) -> Option<WantedMode> {
    let (size, rate) = text.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    Some(WantedMode {
        width: width.parse().ok()?,
        height: height.parse().ok()?,
        rate: rate.trim_end_matches("Hz").parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_consoles_are_read() {
        let read = mode("1920x1200@59.95").unwrap();
        assert_eq!((read.width, read.height, read.rate), (1920, 1200, 59.95));
        assert_eq!(mode("preferred"), None);
        assert_eq!(console(FIRST_CONSOLE + 2), Some(3));
        assert_eq!(console(FIRST_CONSOLE + 12), None);
        assert_eq!(console(0x61), None);
    }
}
