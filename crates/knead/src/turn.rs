//! Turns the built-in screen with the device. The sensor is only on while
//! that is wanted: folded into a tablet, or always where nothing folds.

use std::sync::mpsc;

use smithay::reexports::{
    calloop::channel::{Event, Sender, channel},
    input::{Device, DeviceCapability, event::switch::Switch},
};
use tracing::{info, warn};
use zbus::{
    blocking::{Connection, Proxy, proxy::Builder},
    proxy::CacheProperties,
};

use crate::state::Knead;

const SENSOR: &str = "net.hadess.SensorProxy";
const HELD: &str = "AccelerometerOrientation";

#[derive(Default)]
pub struct Turning {
    /// The device is folded into a tablet.
    pub tablet: bool,
    /// Turns the sensor on and off, once it has been needed.
    sensor: Option<mpsc::Sender<bool>>,
    on: bool,
    /// There is no sensor.
    missing: bool,
    /// How the screen is turned now, if not as in the settings.
    pub way: Option<u32>,
}

/// The numbers `monitors.json` uses.
fn way(held: &str) -> Option<u32> {
    match held {
        "normal" => Some(0),
        "left-up" => Some(1),
        "bottom-up" => Some(2),
        "right-up" => Some(3),
        _ => None,
    }
}

fn sensor(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Builder::new(bus)
        .destination(SENSOR)?
        .path("/net/hadess/SensorProxy")?
        .interface(SENSOR)?
        .cache_properties(CacheProperties::No)
        .build()
}

/// Nothing is sent if there is no sensor.
fn watch(to: &Sender<Option<String>>, wanted: &mpsc::Receiver<bool>) -> zbus::Result<()> {
    let bus = Connection::system()?;
    let proxy = sensor(&bus)?;
    if !proxy.get_property::<bool>("HasAccelerometer")? {
        let _ = to.send(None);
        return Ok(());
    }
    let changes = Proxy::new(
        &bus,
        SENSOR,
        "/net/hadess/SensorProxy",
        "org.freedesktop.DBus.Properties",
    )?
    .receive_signal("PropertiesChanged")?;
    let (reader, tell) = (proxy.clone(), to.clone());
    std::thread::spawn(move || {
        for _ in changes {
            let Ok(held) = reader.get_property(HELD) else {
                continue;
            };
            if tell.send(Some(held)).is_err() {
                return;
            }
        }
    });
    for on in wanted {
        if on {
            proxy.call_method("ClaimAccelerometer", &())?;
            let _ = to.send(Some(proxy.get_property(HELD)?));
        } else {
            proxy.call_method("ReleaseAccelerometer", &())?;
        }
    }
    Ok(())
}

fn folds(device: &Device) -> bool {
    device.has_capability(DeviceCapability::Switch)
        && device.switch_has_switch(Switch::TabletMode) == Ok(true)
}

impl Knead {
    pub fn has_device(&self, is: impl Fn(&Device) -> bool) -> bool {
        self.tty.as_ref().is_some_and(|t| t.devices.iter().any(is))
    }

    /// There is a screen to hold in the hand, as far as is known.
    pub fn can_turn(&self) -> bool {
        !self.turning.missing && self.has_device(|d| d.has_capability(DeviceCapability::Touch))
    }

    /// The device was folded, or a setting or a device changed.
    pub fn check_turning(&mut self) {
        let held = self.can_turn() && (self.turning.tablet || !self.has_device(folds));
        let on = held && self.world.look.turn_screen;
        if on != self.turning.on {
            self.turning.on = on;
            if on && self.turning.sensor.is_none() {
                self.start_sensor();
            }
            if let Some(sensor) = &self.turning.sensor {
                let _ = sensor.send(on);
            }
        }
        // Switched off, the screen stays as it is until it is unfolded.
        if !held {
            self.turn_to(None);
        }
        self.check_typing();
    }

    fn start_sensor(&mut self) {
        let (to, from) = channel::<Option<String>>();
        let added = self.handle.insert_source(from, |event, (), state| {
            state.watch.woke(crate::slow::Why::Turn);
            let Event::Msg(held) = event else {
                return;
            };
            match held {
                None => {
                    state.turning.missing = true;
                    state.check_turning();
                }
                Some(held) if state.turning.on => {
                    if let Some(way) = way(&held) {
                        state.turn_to(Some(way));
                    }
                }
                Some(_) => {}
            }
        });
        if let Err(error) = added {
            return warn!("the screen will not turn: {error}");
        }
        let (ask, wanted) = mpsc::channel();
        self.turning.sensor = Some(ask);
        std::thread::spawn(move || {
            if let Err(error) = watch(&to, &wanted) {
                info!("the screen will not turn: {error}");
                let _ = to.send(None);
            }
        });
    }

    fn turn_to(&mut self, way: Option<u32>) {
        if self.turning.way != way {
            self.turning.way = way;
            // What is touched is about to be somewhere else.
            self.fingers_gone();
            self.use_monitors();
        }
    }
}
