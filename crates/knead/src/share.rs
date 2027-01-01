//! Lets the desktop portal share a screen or a window with an app, such as a
//! call. The portal BOS ships was made for Hyprland, so this speaks the three
//! protocols it needs: a list of windows, copies of a screen, and copies of a
//! window.
//!
//! Nothing is copied while the screen is locked. Whoever is watching keeps the
//! last picture from before.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use knead_core::{Action, WindowId};
use knead_render::{Item, Target};
use smithay::{
    output::Output,
    reexports::{
        calloop::timer::TimeoutAction,
        wayland_protocols_wlr::{
            foreign_toplevel::v1::server::{
                zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1},
                zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1},
            },
            screencopy::v1::server::{
                zwlr_screencopy_frame_v1::{self as screen_frame, ZwlrScreencopyFrameV1},
                zwlr_screencopy_manager_v1::{self as screens, ZwlrScreencopyManagerV1},
            },
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource,
            backend::ClientId,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::Point,
    wayland::{
        Dispatch2, GlobalDispatch2, dmabuf::get_dmabuf, seat::WaylandFocus,
        shm::with_buffer_contents,
    },
};
use tracing::warn;

use crate::{capture::fill, sandbox::trusted, state::Knead};

/// Made from the protocol file, which belongs to Hyprland.
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    missing_docs,
    clippy::all,
    clippy::pedantic
)]
mod export {
    use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/hyprland-toplevel-export-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/hyprland-toplevel-export-v1.xml");
}

/// The same, for telling the portal which window a handle stands for.
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    missing_docs,
    clippy::all,
    clippy::pedantic
)]
mod mapping {
    use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::*;
    use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::__interfaces::*;
        use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/hyprland-toplevel-mapping-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/hyprland-toplevel-mapping-v1.xml");
}

use export::{
    hyprland_toplevel_export_frame_v1::{self as window_frame, HyprlandToplevelExportFrameV1},
    hyprland_toplevel_export_manager_v1::{self as windows, HyprlandToplevelExportManagerV1},
};

use mapping::{
    hyprland_toplevel_mapping_manager_v1::{self as names, HyprlandToplevelMappingManagerV1},
    hyprland_toplevel_window_mapping_handle_v1::{
        self as name, HyprlandToplevelWindowMappingHandleV1,
    },
};

/// DRM's name for the same layout as `wl_shm`'s `Xrgb8888`.
const XRGB: u32 = u32::from_le_bytes(*b"XR24");
/// This many copies is somebody watching, and not a screenshot.
const WATCHING: u32 = 4;
/// Without a copy, or a request for one, for this long, they have stopped.
const QUIET: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// A part of a screen, in its pixels from its top left corner.
    Screen(String, (i32, i32)),
    Window(WindowId),
}

enum Frame {
    Screen(ZwlrScreencopyFrameV1),
    Window(HyprlandToplevelExportFrameV1),
}

/// A copy that was asked for.
struct Wanted {
    frame: Frame,
    client: ClientId,
    source: Source,
    pointer: bool,
    buffer: WlBuffer,
    /// Only once something has changed.
    patient: bool,
}

struct Watcher {
    copies: u32,
    last: Instant,
}

/// What a window list was last told about a window.
#[derive(Clone, PartialEq, Default)]
struct Told {
    app: String,
    title: String,
    active: bool,
    fullscreen: bool,
}

#[derive(Default)]
pub struct Sharing {
    wanted: Vec<Wanted>,
    /// How often each screen and window has changed, while anyone cares.
    changes: Vec<(Source, u64)>,
    /// Which of those changes each app has a copy of.
    copied: Vec<(ClientId, Source, u64)>,
    watchers: HashMap<ClientId, Watcher>,
    ticking: bool,
    lists: Vec<ZwlrForeignToplevelManagerV1>,
    handles: Vec<(WindowId, ZwlrForeignToplevelHandleV1)>,
    told: HashMap<WindowId, Told>,
    /// A window may be ready to be copied.
    due: bool,
}

pub struct Global;
pub struct List;
pub struct Handle(WindowId);
pub struct Copies;

pub struct FrameData {
    source: Option<Source>,
    pointer: bool,
    used: AtomicBool,
}

impl Sharing {
    pub fn new(display: &DisplayHandle) -> Self {
        // Before the list, so that the portal can ask about each window in it.
        display.create_global::<Knead, HyprlandToplevelMappingManagerV1, _>(1, Global);
        display.create_global::<Knead, ZwlrForeignToplevelManagerV1, _>(3, Global);
        display.create_global::<Knead, ZwlrScreencopyManagerV1, _>(3, Global);
        display.create_global::<Knead, HyprlandToplevelExportManagerV1, _>(2, Global);
        Self::default()
    }

    fn changes(&self, source: &Source) -> u64 {
        let same = |(s, _): &&(Source, u64)| same_place(s, source);
        self.changes.iter().find(same).map_or(0, |(_, n)| *n)
    }

    fn changed(&mut self, source: &Source) {
        match self.changes.iter_mut().find(|(s, _)| same_place(s, source)) {
            Some((_, n)) => *n += 1,
            None => self.changes.push((source.clone(), 1)),
        }
    }

    /// Whether an app has yet to see how something looks now.
    fn is_news(&self, wanted: &Wanted) -> bool {
        let mut copied = self.copied.iter();
        let seen = copied.find(|(c, s, _)| *c == wanted.client && *s == wanted.source);
        !wanted.patient || seen.is_none_or(|(_, _, n)| *n != self.changes(&wanted.source))
    }

    fn delivered(&mut self, wanted: &Wanted) {
        let now = self.changes(&wanted.source);
        self.copied
            .retain(|(c, s, _)| *c != wanted.client || *s != wanted.source);
        let entry = (wanted.client.clone(), wanted.source.clone(), now);
        self.copied.push(entry);
        let watcher = self.watchers.entry(wanted.client.clone());
        let watcher = watcher.or_insert_with(|| Watcher {
            copies: 0,
            last: Instant::now(),
        });
        watcher.copies += 1;
        watcher.last = Instant::now();
    }

    /// Whether an app is watching the screen or a window.
    pub fn active(&self) -> bool {
        self.watchers.values().any(|w| w.copies >= WATCHING)
    }
}

/// All parts of a screen change together.
fn same_place(a: &Source, b: &Source) -> bool {
    match (a, b) {
        (Source::Screen(a, _), Source::Screen(b, _)) => a == b,
        _ => a == b,
    }
}

impl Frame {
    fn describe(&self, (w, h): (i32, i32)) {
        let (w, h) = (w.max(1) as u32, h.max(1) as u32);
        let shm = wl_shm::Format::Xrgb8888;
        match self {
            Self::Screen(f) => {
                f.buffer(shm, w, h, w * 4);
                if f.version() >= 3 {
                    f.linux_dmabuf(XRGB, w, h);
                    f.buffer_done();
                }
            }
            Self::Window(f) => {
                f.buffer(shm, w, h, w * 4);
                f.linux_dmabuf(XRGB, w, h);
                f.buffer_done();
            }
        }
    }

    fn done(&self, damage: bool, (w, h): (i32, i32)) {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: it only writes to the value passed to it.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
        let seconds = now.tv_sec as u64;
        let (high, low, nanos) = ((seconds >> 32) as u32, seconds as u32, now.tv_nsec as u32);
        let (w, h) = (w as u32, h as u32);
        match self {
            Self::Screen(f) => {
                f.flags(screen_frame::Flags::empty());
                if damage && f.version() >= 2 {
                    f.damage(0, 0, w, h);
                }
                f.ready(high, low, nanos);
            }
            Self::Window(f) => {
                f.flags(window_frame::Flags::empty());
                if damage {
                    f.damage(0, 0, w, h);
                }
                f.ready(high, low, nanos);
            }
        }
    }

    fn fail(&self) {
        match self {
            Self::Screen(f) => f.failed(),
            Self::Window(f) => f.failed(),
        }
    }
}

fn size_of(buffer: &WlBuffer) -> Option<(i32, i32)> {
    if let Ok(shared) = get_dmabuf(buffer) {
        use smithay::backend::allocator::Buffer;
        let size = shared.size();
        return Some((size.w, size.h));
    }
    with_buffer_contents(buffer, |_, _, data| (data.width, data.height)).ok()
}

/// Draw a copy into an app's buffer, on the GPU if the buffer is there.
fn copy_into(
    buffer: &WlBuffer,
    size: (i32, i32),
    draw: impl FnOnce(Target) -> anyhow::Result<()>,
) -> bool {
    let drawn = if let Ok(shared) = get_dmabuf(buffer) {
        draw(Target::Shared(&mut shared.clone()))
    } else {
        let mut pixels = Vec::new();
        draw(Target::Pixels(&mut pixels)).map(|()| {
            if !fill(buffer, &pixels, size) {
                warn!("an app's buffer does not fit what it asked for");
            }
        })
    };
    if let Err(error) = &drawn {
        warn!("could not make a copy to share: {error:#}");
    }
    drawn.is_ok()
}

impl Knead {
    /// The size of a window in pixels, and the scale of the screen it is on.
    fn pixels_of(&mut self, id: WindowId) -> Option<((i32, i32), f64)> {
        let size = self.windows.get(&id)?.geometry().size;
        let screen = self.screen_of(id)?;
        let scale = self.on(&screen, |state| state.scale())?;
        let whole = |n: i32| ((f64::from(n) * scale).round() as i32).max(1);
        Some(((whole(size.w), whole(size.h)), scale))
    }

    fn offer(&mut self, frame: &Frame, source: Option<&Source>, region: Option<(i32, i32)>) {
        let size = match source {
            Some(Source::Window(id)) => self.pixels_of(*id).map(|(size, _)| size),
            Some(Source::Screen(name, _)) => region.or_else(|| {
                let size = self.on(name, |state| state.output.current_mode())??.size;
                Some((size.w, size.h))
            }),
            None => None,
        };
        match size {
            Some(size) => frame.describe(size),
            None => frame.fail(),
        }
    }

    fn want(
        &mut self,
        frame: Frame,
        client: &Client,
        data: &FrameData,
        buffer: WlBuffer,
        patient: bool,
    ) {
        let Some(source) = data.source.clone() else {
            return frame.fail();
        };
        let wanted = Wanted {
            frame,
            client: client.id(),
            source,
            pointer: data.pointer,
            buffer,
            patient,
        };
        let news = self.sharing.is_news(&wanted);
        match &wanted.source {
            Source::Screen(name, _) => {
                if news {
                    let name = name.clone();
                    self.on(&name, Self::queue_redraw);
                }
            }
            Source::Window(id) => {
                self.sharing.due = true;
                // Hidden windows are left to sleep, except while watched.
                let id = *id;
                if let Some(screen) = self.screen_of(id) {
                    self.on(&screen, |state| {
                        let seen = state.world.visible().iter().any(|p| p.id == id);
                        if let Some(window) = state.windows.get(&id).filter(|_| !seen) {
                            let output = state.output.clone();
                            window.send_frame(&output, state.uptime(), None, |_, _| {
                                Some(output.clone())
                            });
                        }
                    });
                }
            }
        }
        if let Some(watcher) = self.sharing.watchers.get_mut(&wanted.client) {
            watcher.last = Instant::now();
        }
        self.sharing.wanted.push(wanted);
        self.watch_the_watchers();
    }

    /// A screen was drawn. Copy it for whoever is waiting.
    pub fn share_screen(&mut self, items: &[Item], drawn: bool) {
        let here = Source::Screen(self.output.name(), (0, 0));
        if drawn {
            self.sharing.changed(&here);
        }
        if self.sharing.wanted.is_empty() || self.locked() || self.paused() || self.lock.animating()
        {
            return;
        }
        let ready: Vec<bool> = self
            .sharing
            .wanted
            .iter()
            .map(|w| same_place(&w.source, &here) && self.sharing.is_news(w))
            .collect();
        let mut ready = ready.into_iter();
        let now: Vec<Wanted> = self
            .sharing
            .wanted
            .extract_if(.., |_| ready.next().unwrap_or(false))
            .collect();
        let (main, scale) = (self.output.name(), self.scale());
        for wanted in now {
            let Source::Screen(_, corner) = wanted.source else {
                continue;
            };
            let Some(size) = size_of(&wanted.buffer) else {
                wanted.frame.fail();
                continue;
            };
            let gfx = &mut self.gfx;
            let made = copy_into(&wanted.buffer, size, |target| {
                gfx.copy_screen(&main, items, scale, wanted.pointer, corner, size, target)
            });
            self.finish(&wanted, made, size);
        }
    }

    fn finish(&mut self, wanted: &Wanted, made: bool, size: (i32, i32)) {
        if made {
            self.sharing.delivered(wanted);
            wanted.frame.done(wanted.patient, size);
        } else {
            wanted.frame.fail();
        }
    }

    /// An app drew in one of its windows.
    pub fn window_drew(&mut self, id: WindowId) {
        let source = Source::Window(id);
        self.sharing.changed(&source);
        if self.sharing.wanted.iter().any(|w| w.source == source) {
            self.sharing.due = true;
        }
    }

    pub fn share_windows(&mut self) {
        if !self.sharing.due || self.locked() || self.paused() {
            return;
        }
        self.sharing.due = false;
        let ready: Vec<bool> = self
            .sharing
            .wanted
            .iter()
            .map(|w| matches!(w.source, Source::Window(_)) && self.sharing.is_news(w))
            .collect();
        let mut ready = ready.into_iter();
        let now: Vec<Wanted> = self
            .sharing
            .wanted
            .extract_if(.., |_| ready.next().unwrap_or(false))
            .collect();
        for wanted in now {
            let Source::Window(id) = wanted.source else {
                continue;
            };
            let window = self.windows.get(&id).cloned();
            let surface = window.as_ref().and_then(|w| w.wl_surface());
            let known = self.pixels_of(id).zip(size_of(&wanted.buffer));
            let (Some(window), Some(surface), Some(((_, scale), size))) = (&window, surface, known)
            else {
                wanted.frame.fail();
                continue;
            };
            let pointer = wanted.pointer.then(|| self.pointer_over(id)).flatten();
            let (geometry, main) = (window.geometry(), self.output.name());
            let gfx = &mut self.gfx;
            let made = copy_into(&wanted.buffer, size, |target| {
                gfx.copy_window(
                    &main,
                    &surface,
                    geometry,
                    pointer.as_ref(),
                    scale,
                    size,
                    target,
                )
            });
            self.finish(&wanted, made, size);
        }
    }

    /// See [`knead_ipc::Request::Picture`].
    pub fn picture_of(
        &mut self,
        id: WindowId,
        most: u32,
        file: &std::path::Path,
    ) -> Result<(i32, i32), String> {
        let window = self.windows.get(&id).cloned().ok_or("no such window")?;
        let surface = window.wl_surface().ok_or("it has nothing to show")?;
        let geometry = window.geometry();
        let (w, h) = (f64::from(geometry.size.w), f64::from(geometry.size.h));
        let scale = (f64::from(most.clamp(16, 2048)) / w.max(h).max(1.0)).min(1.0);
        let pixels = |n: f64| ((n * scale).round() as i32).max(1);
        let size = (pixels(w), pixels(h));
        let (main, mut picture) = (self.output.name(), Vec::new());
        let target = Target::Pixels(&mut picture);
        self.gfx
            .copy_window(&main, &surface, geometry, None, scale, size, target)
            .map_err(|e| e.to_string())?;
        std::fs::write(file, picture).map_err(|e| e.to_string())?;
        Ok(size)
    }

    /// The pointer, measured from the corner of a window it is over.
    fn pointer_over(&self, id: WindowId) -> Option<knead_render::Pointer> {
        let placed = self.world.visible().into_iter().find(|p| p.id == id)?;
        let border = if placed.fullscreen {
            0.0
        } else {
            self.border_of(id)
        };
        let r = placed.rect.inset(border * placed.scale);
        let at = self.pointer_at;
        let Some(Item::Pointer(mut pointer)) = self.pointer_item() else {
            return None;
        };
        if !r.contains(knead_core::Point { x: at.x, y: at.y }) {
            return None;
        }
        pointer.at = at - Point::from((r.x, r.y));
        Some(pointer)
    }

    /// Notice when somebody starts watching, and when they stop.
    fn watch_the_watchers(&mut self) {
        if std::mem::replace(&mut self.sharing.ticking, true) {
            return;
        }
        let mut before = self.sharing.active();
        self.timer(Duration::from_millis(500), move |state| {
            let sharing = &mut state.sharing;
            let waiting: Vec<ClientId> = sharing.wanted.iter().map(|w| w.client.clone()).collect();
            sharing
                .watchers
                .retain(|client, w| waiting.contains(client) || w.last.elapsed() < QUIET);
            let now = sharing.active();
            if now != before {
                before = now;
                state.scripts.dirty = true;
            }
            if state.sharing.watchers.is_empty() && state.sharing.wanted.is_empty() {
                state.sharing.ticking = false;
                state.sharing.changes.clear();
                state.sharing.copied.clear();
                return TimeoutAction::Drop;
            }
            TimeoutAction::ToDuration(Duration::from_millis(500))
        });
    }

    // The list of windows

    /// Tell whoever keeps a list of windows what changed.
    pub fn list_windows(&mut self) {
        if self.sharing.lists.is_empty() {
            return;
        }
        let mut now = HashMap::new();
        for (here, space) in self.every_space() {
            for window in space.windows {
                let (app, title) = self.names(window.id);
                let told = Told {
                    app: app.unwrap_or_default(),
                    title: title.unwrap_or_default(),
                    active: here && window.focused,
                    fullscreen: window.fullscreen,
                };
                now.insert(window.id, told);
            }
        }
        self.sharing.handles.retain(|(id, handle)| {
            if !now.contains_key(id) {
                handle.closed();
            }
            handle.is_alive() && now.contains_key(id)
        });
        let before = std::mem::replace(&mut self.sharing.told, now.clone());
        let mut ids: Vec<_> = now.keys().copied().collect();
        ids.sort();
        for id in ids {
            let told = &now[&id];
            match before.get(&id) {
                Some(old) if old == told => {}
                Some(old) => {
                    for (_, handle) in self.sharing.handles.iter().filter(|(i, _)| *i == id) {
                        tell(handle, told, Some(old));
                    }
                }
                None => {
                    for list in self.sharing.lists.clone() {
                        self.introduce(&list, id, told);
                    }
                }
            }
        }
    }

    fn introduce(&mut self, list: &ZwlrForeignToplevelManagerV1, id: WindowId, told: &Told) {
        let Some(client) = list.client() else {
            return;
        };
        let made = client.create_resource::<ZwlrForeignToplevelHandleV1, _, Self>(
            &self.display,
            list.version(),
            Handle(id),
        );
        if let Ok(handle) = made {
            list.toplevel(&handle);
            tell(&handle, told, None);
            self.sharing.handles.push((id, handle));
        }
    }
}

fn tell(to: &ZwlrForeignToplevelHandleV1, now: &Told, before: Option<&Told>) {
    if before.is_none_or(|b| b.title != now.title) {
        to.title(now.title.clone());
    }
    if before.is_none_or(|b| b.app != now.app) {
        to.app_id(now.app.clone());
    }
    let mut state = Vec::new();
    if now.active {
        state.extend((handle::State::Activated as u32).to_ne_bytes());
    }
    if now.fullscreen && to.version() >= 2 {
        state.extend((handle::State::Fullscreen as u32).to_ne_bytes());
    }
    to.state(state);
    to.done();
}

impl GlobalDispatch2<ZwlrForeignToplevelManagerV1, Knead> for Global {
    fn bind(
        &self,
        state: &mut Knead,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        init: &mut DataInit<'_, Knead>,
    ) {
        // Up to date first, so that the newcomer hears of each window once.
        state.list_windows();
        let first = state.sharing.lists.is_empty();
        let list = init.init(resource, List);
        state.sharing.lists.push(list.clone());
        if first {
            state.sharing.told.clear();
            state.list_windows();
            return;
        }
        for (id, told) in state.sharing.told.clone() {
            state.introduce(&list, id, &told);
        }
    }

    fn can_view(&self, client: &Client) -> bool {
        trusted(client)
    }
}

impl Dispatch2<ZwlrForeignToplevelManagerV1, Knead> for List {
    fn request(
        &self,
        state: &mut Knead,
        _: &Client,
        list: &ZwlrForeignToplevelManagerV1,
        request: manager::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
        if let manager::Request::Stop = request {
            state.sharing.lists.retain(|l| l != list);
            list.finished();
        }
    }

    fn destroyed(&self, state: &mut Knead, _: ClientId, list: &ZwlrForeignToplevelManagerV1) {
        state.sharing.lists.retain(|l| l != list);
    }
}

impl Dispatch2<ZwlrForeignToplevelHandleV1, Knead> for Handle {
    fn request(
        &self,
        state: &mut Knead,
        _: &Client,
        _: &ZwlrForeignToplevelHandleV1,
        request: handle::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
        if state.locked() {
            return;
        }
        match request {
            handle::Request::Activate { .. } => {
                let _ = state.act(&Action::Show { window: self.0 });
            }
            handle::Request::Close => {
                if let Some(toplevel) = state.toplevel(self.0) {
                    toplevel.send_close();
                }
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Knead, _: ClientId, handle: &ZwlrForeignToplevelHandleV1) {
        state.sharing.handles.retain(|(_, h)| h != handle);
    }
}

impl GlobalDispatch2<ZwlrScreencopyManagerV1, Knead> for Global {
    fn bind(
        &self,
        _: &mut Knead,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        init: &mut DataInit<'_, Knead>,
    ) {
        init.init(resource, Copies);
    }

    fn can_view(&self, client: &Client) -> bool {
        trusted(client)
    }
}

impl Dispatch2<ZwlrScreencopyManagerV1, Knead> for Copies {
    fn request(
        &self,
        state: &mut Knead,
        _: &Client,
        _: &ZwlrScreencopyManagerV1,
        request: screens::Request,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        let (frame, pointer, output, region) = match request {
            screens::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            screens::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (frame, overlay_cursor, output, Some([x, y, width, height])),
            _ => return,
        };
        let output = Output::from_resource(&output);
        let mut size = None;
        let source = output.and_then(|output| {
            let all = output.current_mode()?.size;
            let Some([x, y, w, h]) = region else {
                return Some(Source::Screen(output.name(), (0, 0)));
            };
            let scale = output.current_scale().fractional_scale();
            let pixels = |n: i32| (f64::from(n) * scale).round() as i32;
            let corner = (pixels(x).clamp(0, all.w), pixels(y).clamp(0, all.h));
            let part = (
                pixels(w).min(all.w - corner.0),
                pixels(h).min(all.h - corner.1),
            );
            size = Some(part);
            (part.0 > 0 && part.1 > 0).then(|| Source::Screen(output.name(), corner))
        });
        let data = FrameData {
            source: source.clone(),
            pointer: pointer != 0,
            used: AtomicBool::new(false),
        };
        let frame = Frame::Screen(init.init(frame, data));
        state.offer(&frame, source.as_ref(), size);
    }
}

impl Dispatch2<ZwlrScreencopyFrameV1, Knead> for FrameData {
    fn request(
        &self,
        state: &mut Knead,
        client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: screen_frame::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
        let (buffer, patient) = match request {
            screen_frame::Request::Copy { buffer } => (buffer, false),
            screen_frame::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        if self.used.swap(true, Ordering::Relaxed) {
            frame.post_error(screen_frame::Error::AlreadyUsed, "one copy for each frame");
            return;
        }
        let frame = Frame::Screen(frame.clone());
        state.want(frame, client, self, buffer, patient);
    }

    fn destroyed(&self, state: &mut Knead, _: ClientId, frame: &ZwlrScreencopyFrameV1) {
        let ours = |w: &Wanted| matches!(&w.frame, Frame::Screen(f) if f == frame);
        state.sharing.wanted.retain(|w| !ours(w));
    }
}

impl GlobalDispatch2<HyprlandToplevelExportManagerV1, Knead> for Global {
    fn bind(
        &self,
        _: &mut Knead,
        _: &DisplayHandle,
        _: &Client,
        resource: New<HyprlandToplevelExportManagerV1>,
        init: &mut DataInit<'_, Knead>,
    ) {
        init.init(resource, Copies);
    }

    fn can_view(&self, client: &Client) -> bool {
        trusted(client)
    }
}

impl Dispatch2<HyprlandToplevelExportManagerV1, Knead> for Copies {
    fn request(
        &self,
        state: &mut Knead,
        _: &Client,
        _: &HyprlandToplevelExportManagerV1,
        request: windows::Request,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        let (frame, pointer, id) = match request {
            windows::Request::CaptureToplevel {
                frame,
                overlay_cursor,
                handle,
            } => (frame, overlay_cursor, Some(WindowId(handle.into()))),
            windows::Request::CaptureToplevelWithWlrToplevelHandle {
                frame,
                overlay_cursor,
                handle,
            } => (frame, overlay_cursor, handle.data::<Handle>().map(|h| h.0)),
            _ => return,
        };
        let source = id.map(Source::Window);
        let data = FrameData {
            source: source.clone(),
            pointer: pointer != 0,
            used: AtomicBool::new(false),
        };
        let frame = Frame::Window(init.init(frame, data));
        state.offer(&frame, source.as_ref(), None);
    }
}

impl Dispatch2<HyprlandToplevelExportFrameV1, Knead> for FrameData {
    fn request(
        &self,
        state: &mut Knead,
        client: &Client,
        frame: &HyprlandToplevelExportFrameV1,
        request: window_frame::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
        let window_frame::Request::Copy {
            buffer,
            ignore_damage,
        } = request
        else {
            return;
        };
        if self.used.swap(true, Ordering::Relaxed) {
            frame.post_error(window_frame::Error::AlreadyUsed, "one copy for each frame");
            return;
        }
        let frame = Frame::Window(frame.clone());
        state.want(frame, client, self, buffer, ignore_damage == 0);
    }

    fn destroyed(&self, state: &mut Knead, _: ClientId, frame: &HyprlandToplevelExportFrameV1) {
        let ours = |w: &Wanted| matches!(&w.frame, Frame::Window(f) if f == frame);
        state.sharing.wanted.retain(|w| !ours(w));
    }
}

impl GlobalDispatch2<HyprlandToplevelMappingManagerV1, Knead> for Global {
    fn bind(
        &self,
        _: &mut Knead,
        _: &DisplayHandle,
        _: &Client,
        resource: New<HyprlandToplevelMappingManagerV1>,
        init: &mut DataInit<'_, Knead>,
    ) {
        init.init(resource, Copies);
    }

    fn can_view(&self, client: &Client) -> bool {
        trusted(client)
    }
}

impl Dispatch2<HyprlandToplevelMappingManagerV1, Knead> for Copies {
    fn request(
        &self,
        _: &mut Knead,
        _: &Client,
        _: &HyprlandToplevelMappingManagerV1,
        request: names::Request,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        match request {
            names::Request::GetWindowForToplevelWlr { handle, toplevel } => {
                let answer = init.init(handle, Copies);
                match toplevel.data::<Handle>() {
                    Some(Handle(id)) => answer.window_address((id.0 >> 32) as u32, id.0 as u32),
                    None => answer.failed(),
                }
            }
            names::Request::GetWindowForToplevel { handle, .. } => {
                init.init(handle, Copies).failed();
            }
            _ => {}
        }
    }
}

impl Dispatch2<HyprlandToplevelWindowMappingHandleV1, Knead> for Copies {
    fn request(
        &self,
        _: &mut Knead,
        _: &Client,
        _: &HyprlandToplevelWindowMappingHandleV1,
        _: name::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
    }
}
