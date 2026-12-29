//! Fingers on the bar and the panels. Slint scrolls with them by itself.

use i_slint_core::{
    input::{TouchHistory, TouchPhase},
    lengths::LogicalPoint,
    platform::InternalEvent,
};
use slint::platform::WindowEvent;
use smithay_client_toolkit::{
    delegate_touch,
    reexports::client::{
        Connection, QueueHandle,
        protocol::{wl_surface::WlSurface, wl_touch::WlTouch},
    },
    seat::touch::TouchHandler,
};

use super::{App, Host};

struct Finger {
    id: i32,
    on: WlSurface,
    at: LogicalPoint,
}

#[derive(Default)]
pub struct Touch {
    pub device: Option<WlTouch>,
    fingers: Vec<Finger>,
}

impl Drop for Touch {
    fn drop(&mut self) {
        if let Some(device) = self.device.take() {
            device.release();
        }
    }
}

impl<A: App> Host<A> {
    fn finger(&self, finger: &Finger, phase: TouchPhase) {
        if let Some(surface) = self.of(&finger.on) {
            let window = surface.window.clone();
            window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: finger.id,
                position: finger.at,
                phase,
                event_time: None,
                history: TouchHistory::default(),
            }));
        }
    }
}

fn point((x, y): (f64, f64)) -> LogicalPoint {
    LogicalPoint::new(x as f32, y as f32)
}

impl<A: App> TouchHandler for Host<A> {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        serial: u32,
        _: u32,
        surface: WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        self.drags.press = Some((serial, surface.clone()));
        let finger = Finger {
            id,
            on: surface,
            at: point(position),
        };
        self.finger(&finger, TouchPhase::Started);
        self.touch.fingers.push(finger);
    }

    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: u32, _: u32, id: i32) {
        if let Some(i) = self.touch.fingers.iter().position(|f| f.id == id) {
            let finger = self.touch.fingers.swap_remove(i);
            self.finger(&finger, TouchPhase::Ended);
        }
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: u32,
        id: i32,
        position: (f64, f64),
    ) {
        if let Some(i) = self.touch.fingers.iter().position(|f| f.id == id) {
            self.touch.fingers[i].at = point(position);
            self.finger(&self.touch.fingers[i], TouchPhase::Moved);
        }
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }

    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: i32, _: f64) {}

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch) {
        for finger in std::mem::take(&mut self.touch.fingers) {
            self.finger(&finger, TouchPhase::Cancelled);
        }
    }
}

delegate_touch!(@<A: App> Host<A>);
