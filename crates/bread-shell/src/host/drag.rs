//! Dragging things onto the bar, and off it again.

use std::{
    fs::File,
    io::{Read, Write},
    os::fd::OwnedFd,
    path::PathBuf,
    rc::Rc,
};

use slint::{
    LogicalPosition, PhysicalSize,
    platform::{PointerEventButton, WindowEvent, software_renderer::MinimalSoftwareWindow},
};
use smithay_client_toolkit::{
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{DataSourceHandler, DragSource},
    },
    delegate_data_device,
    reexports::client::{
        Connection, QueueHandle,
        globals::GlobalList,
        protocol::{
            wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
            wl_data_source::WlDataSource, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface,
        },
    },
    shell::wlr_layer::LayerSurface,
    shm::{Shm, slot::SlotPool},
};

use super::{
    App, Host, paint,
    sharp::{Sharp, pixels},
    use_scale,
};
use crate::Message;

/// Best first.
const WANTED: [&str; 7] = [
    "text/uri-list",
    "image/png",
    "image/jpeg",
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
];
/// More than this is not kept.
const MOST: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub enum Payload {
    Bytes(Vec<u8>),
    /// Read only if someone asks for it.
    File(PathBuf),
}

struct Outgoing {
    /// Where it started. The drag ends if this goes, so it has to stay, hidden
    /// or not.
    origin: Option<LayerSurface>,
    source: DragSource,
    offers: Vec<(String, Payload)>,
    _icon: Option<(Option<Sharp>, WlSurface, SlotPool)>,
}

#[derive(Default)]
pub struct Drags {
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    outgoing: Option<Outgoing>,
    /// The last press, which a drag has to name.
    pub press: Option<(u32, WlSurface)>,
}

impl Drags {
    pub fn started_from(&self, layer: &LayerSurface) -> bool {
        let out = self.outgoing.as_ref();
        out.is_some_and(|o| o.origin.as_ref() == Some(layer))
    }

    pub fn new<A: App>(globals: &GlobalList, qh: &QueueHandle<Host<A>>) -> Self {
        Self {
            manager: DataDeviceManagerState::bind(globals, qh).ok(),
            ..Self::default()
        }
    }

    pub fn seat<A: App>(&mut self, qh: &QueueHandle<Host<A>>, seat: &WlSeat) {
        self.device = self.manager.as_ref().map(|m| m.get_data_device(qh, seat));
    }
}

fn draw_icon(
    shm: &Shm,
    surface: &WlSurface,
    window: &Rc<MinimalSoftwareWindow>,
    size: (u32, u32),
    sharp: Option<&Sharp>,
    scale: f64,
) -> Option<SlotPool> {
    let (w, h) = (pixels(size.0, scale), pixels(size.1, scale));
    use_scale(window, scale);
    let mut pool = SlotPool::new((w * h * 4) as usize, shm).ok()?;
    let made = pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Abgr8888);
    let (buffer, bytes) = made.ok()?;
    window.set_size(PhysicalSize::new(w, h));
    window.request_redraw();
    window.draw_if_needed(|renderer| paint(renderer, bytes, w));
    buffer.attach_to(surface).ok()?;
    if let Some(sharp) = sharp {
        sharp.fill(size);
    }
    surface.damage_buffer(0, 0, w as i32, h as i32);
    surface.commit();
    Some(pool)
}

impl<A: App> Host<A> {
    /// Let the user drag something out, with a picture of it under the mouse.
    pub fn drag_out(
        &mut self,
        offers: Vec<(String, Payload)>,
        icon: &Rc<MinimalSoftwareWindow>,
        size: (u32, u32),
    ) -> bool {
        let (Some(manager), Some(device)) = (&self.drags.manager, &self.drags.device) else {
            return false;
        };
        let Some((serial, origin)) = self.drags.press.take() else {
            return false;
        };
        let kinds = offers.iter().map(|(kind, _)| kind);
        let source = manager.create_drag_and_drop_source(&self.qh, kinds, DndAction::Copy);
        let surface = self.compositor.create_surface(&self.qh);
        let sharp = self.scaling.as_ref().map(|s| s.watch(&surface, &self.qh));
        source.start_drag(device, &origin, Some(&surface), serial);
        let pool = draw_icon(&self.shm, &surface, icon, size, sharp.as_ref(), self.scale);
        self.drags.outgoing = Some(Outgoing {
            origin: self.of(&origin).map(|s| s.layer.clone()),
            source,
            offers,
            _icon: pool.map(|pool| (sharp, surface, pool)),
        });
        // Knead has the mouse now, so the release will not be seen here.
        if let Some(s) = self.of(&origin) {
            let window = s.window.clone();
            window.dispatch_event(WindowEvent::PointerReleased {
                position: LogicalPosition::new(-9.0, -9.0),
                button: PointerEventButton::Left,
            });
            window.dispatch_event(WindowEvent::PointerExited);
        }
        true
    }

    fn drag_over(&mut self, over: bool) {
        self.with_app(|app, host| app.message(host, Message::DragOver(over)));
    }

    fn drag_ended(&mut self, source: &WlDataSource, taken: bool) {
        let ours = |o: &Outgoing| o.source.inner() == source;
        if self.drags.outgoing.as_ref().is_some_and(ours) {
            self.drags.outgoing = None;
            self.with_app(|app, host| app.message(host, Message::DragEnded(taken)));
        }
    }

    fn offer(&self) -> Option<(DragOffer, String)> {
        // What came from here can stay here.
        if self.drags.outgoing.is_some() {
            return None;
        }
        let offer = self.drags.device.as_ref()?.data().drag_offer()?;
        let kind = offer.with_mime_types(|kinds| {
            let known = |k: &&&str| kinds.iter().any(|other| other == **k);
            WANTED.iter().find(known).map(|k| (*k).to_owned())
        })?;
        Some((offer, kind))
    }
}

impl<A: App> DataDeviceHandler for Host<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        _: f64,
        _: f64,
        _: &WlSurface,
    ) {
        if let Some((offer, kind)) = self.offer() {
            offer.accept_mime_type(offer.serial, Some(kind));
            offer.set_actions(DndAction::Copy, DndAction::Copy);
            self.drag_over(true);
        }
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.drag_over(false);
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, connection: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.drag_over(false);
        let Some((offer, kind)) = self.offer() else {
            return;
        };
        let pipe = match offer.receive(kind.clone()) {
            Ok(pipe) => pipe,
            Err(error) => return tracing::warn!("drop: {error}"),
        };
        // The app is only told to write once this has been sent.
        let _ = connection.flush();
        let (connection, sender) = (connection.clone(), self.sender.clone());
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = File::from(OwnedFd::from(pipe))
                .take(MOST)
                .read_to_end(&mut bytes);
            offer.finish();
            offer.destroy();
            let _ = connection.flush();
            match read {
                Ok(_) => {
                    let _ = sender.send(Message::Dropped(kind, bytes));
                }
                Err(error) => tracing::warn!("drop: {error}"),
            }
        });
    }
}

impl<A: App> DataOfferHandler for Host<A> {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl<A: App> DataSourceHandler for Host<A> {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        kind: String,
        pipe: WritePipe,
    ) {
        let offers = self.drags.outgoing.iter().flat_map(|o| &o.offers);
        let Some(payload) = offers.filter(|(k, _)| *k == kind).map(|(_, p)| p).next() else {
            return;
        };
        let payload = payload.clone();
        std::thread::spawn(move || {
            let mut pipe = File::from(OwnedFd::from(pipe));
            let sent = match payload {
                Payload::Bytes(bytes) => pipe.write_all(&bytes),
                Payload::File(path) => {
                    File::open(path).and_then(|mut f| std::io::copy(&mut f, &mut pipe).map(|_| ()))
                }
            };
            if let Err(error) = sent {
                tracing::warn!("drag: {error}");
            }
        });
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.drag_ended(source, false);
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.drag_ended(source, true);
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

delegate_data_device!(@<A: App> Host<A>);
