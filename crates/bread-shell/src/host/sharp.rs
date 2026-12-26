//! Draws in the screen's own pixels, whatever the scale, so that nothing has
//! to be stretched.

use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, QueueHandle, delegate_noop, globals::GlobalList,
    protocol::wl_surface::WlSurface,
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use super::{App, Host};

pub struct Scaling {
    manager: WpFractionalScaleManagerV1,
    viewporter: WpViewporter,
}

impl Scaling {
    pub fn new<A: App>(globals: &GlobalList, qh: &QueueHandle<Host<A>>) -> Option<Self> {
        Some(Self {
            manager: globals.bind(qh, 1..=1, ()).ok()?,
            viewporter: globals.bind(qh, 1..=1, ()).ok()?,
        })
    }

    pub fn watch<A: App>(&self, surface: &WlSurface, qh: &QueueHandle<Host<A>>) -> Sharp {
        Sharp {
            scale: self
                .manager
                .get_fractional_scale(surface, qh, surface.clone()),
            viewport: self.viewporter.get_viewport(surface, qh, ()),
        }
    }
}

/// Goes before the surface it belongs to.
pub struct Sharp {
    scale: WpFractionalScaleV1,
    viewport: WpViewport,
}

impl Sharp {
    /// How much room the picture takes, however many pixels it has.
    pub fn fill(&self, (w, h): (u32, u32)) {
        self.viewport.set_destination(w as i32, h as i32);
    }
}

impl Drop for Sharp {
    fn drop(&mut self) {
        self.scale.destroy();
        self.viewport.destroy();
    }
}

/// A length in the screen's own pixels.
pub fn pixels(length: u32, scale: f64) -> u32 {
    ((f64::from(length) * scale).round() as u32).max(1)
}

impl<A: App> Dispatch<WpFractionalScaleV1, WlSurface> for Host<A> {
    fn event(
        host: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            host.rescaled(surface, f64::from(scale) / 120.0);
        }
    }
}

delegate_noop!(@<A: App> Host<A>: WpFractionalScaleManagerV1);
delegate_noop!(@<A: App> Host<A>: WpViewporter);
delegate_noop!(@<A: App> Host<A>: WpViewport);
