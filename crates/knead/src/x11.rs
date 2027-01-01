//! X11 apps, through Xwayland. Only a socket waits for them: Xwayland starts
//! when the first app connects, and leaves after the last one.

use std::{
    fs,
    io::Write,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::PermissionsExt, net::UnixListener},
    },
    process::Stdio,
    time::Duration,
};

use knead_core::{Action, Rect, WindowId};
use knead_render::{Item, Window as Drawn};
use smithay::{
    desktop::{Window, WindowSurfaceType},
    reexports::{
        calloop::{
            Interest, Mode, PostAction, RegistrationToken, channel, generic::Generic,
            timer::TimeoutAction,
        },
        wayland_server::{Client, protocol::wl_surface::WlSurface},
        x11rb::{
            self,
            connection::Connection as _,
            protocol::{
                res::ConnectionExt as _,
                xproto::{AtomEnum, PropMode},
            },
            wrapper::ConnectionExt as _,
        },
    },
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::{CompositorHandler as _, get_parent},
        seat::WaylandFocus,
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, WmWindowType, XwmId, settings::Value},
    },
};
use tracing::{info, warn};

use crate::{
    focus::Under,
    input::Mouse,
    state::{Hit, Knead},
};

/// Added to an X11 window's number, for the render keys of loose windows.
const LOOSE: u64 = 1 << 53;

#[derive(Default)]
pub struct X11 {
    /// The display apps are told to use.
    pub display: Option<u32>,
    listening: Option<RegistrationToken>,
    server: Option<RegistrationToken>,
    /// Xwayland, as an app of ours.
    client: Option<Client>,
    /// Will ask whether any app still needs Xwayland.
    leaving: Option<RegistrationToken>,
    pub wm: Option<X11Wm>,
    /// Menus and tooltips, which place themselves. The newest are last.
    loose: Vec<Window>,
}

fn lock_file(display: u32) -> String {
    format!("/tmp/.X{display}-lock")
}

fn socket_file(display: u32) -> String {
    format!("/tmp/.X11-unix/X{display}")
}

/// Claim a display number, unless a running X server has it.
fn claim(display: u32) -> Option<UnixListener> {
    let path = lock_file(display);
    if let Ok(text) = fs::read_to_string(&path) {
        let owner = text.trim().parse::<i32>().ok()?;
        // SAFETY: signal 0 only asks whether the process is there.
        let gone = unsafe { libc::kill(owner, 0) } < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if !gone {
            return None;
        }
        fs::remove_file(&path).ok()?;
    }
    let mut lock = fs::File::create_new(&path).ok()?;
    let _ = writeln!(lock, "{:>10}", std::process::id());
    let _ = fs::remove_file(socket_file(display));
    let listener = UnixListener::bind(socket_file(display));
    if listener.is_err() {
        let _ = fs::remove_file(path);
    }
    listener.ok()
}

/// Ends the Xwayland for a display, by asking our own child to stop. Killing
/// its Wayland client instead only takes effect at the next event, which an
/// idle session may not have.
fn stop_xwayland(display: u32) {
    let wanted = format!(":{display}");
    let Ok(entries) = fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(") ") else {
            continue;
        };
        let parent = rest
            .split_whitespace()
            .nth(1)
            .and_then(|p| p.parse::<i32>().ok());
        if parent != Some(std::process::id() as i32) {
            continue;
        }
        let Ok(cmd) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let mut args = cmd.split(|b| *b == 0);
        let name = args.next().unwrap_or_default();
        let number = args.next().unwrap_or_default();
        if name.ends_with(b"Xwayland") && number == wanted.as_bytes() {
            // SAFETY: a plain signal to our own child.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

fn give_up(display: u32) {
    let _ = fs::remove_file(socket_file(display));
    let _ = fs::remove_file(lock_file(display));
}

/// How many X11 apps are connected, with windows or without.
fn count_apps(display: u32) -> Option<usize> {
    let (connection, _) = x11rb::connect(Some(&format!(":{display}"))).ok()?;
    let clients = connection.res_query_clients().ok()?.reply().ok()?.clients;
    // Not Xwayland itself, Knead, or this question.
    Some(clients.len().saturating_sub(3))
}

/// For apps that look up the size of text there.
fn write_dpi(display: u32, dpi: i32) -> Option<()> {
    let (connection, screen) = x11rb::connect(Some(&format!(":{display}"))).ok()?;
    let root = connection.setup().roots[screen].root;
    let text = format!("Xft.dpi:\t{dpi}\n");
    let (name, kind) = (AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING);
    let change = connection.change_property8(PropMode::REPLACE, root, name, kind, text.as_bytes());
    change.ok()?.check().ok()
}

pub fn is_dialog(window: &X11Surface) -> bool {
    let kind = matches!(
        window.window_type(),
        Some(
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Toolbar
                | WmWindowType::Utility
        )
    );
    kind || window.is_modal() || window.is_transient_for().is_some()
}

/// Some apps draw their own shadow around what is seen, inside their window.
/// The window is that much bigger than its place, and starts before it.
fn with_shadow(
    seen: Rectangle<i32, Logical>,
    (left, right, top, bottom): (i32, i32, i32, i32),
) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (seen.loc.x - left, seen.loc.y - top).into(),
        (seen.size.w + left + right, seen.size.h + top + bottom).into(),
    )
}

fn whole_window(window: &X11Surface, seen: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let frame = window.frame_extents();
    with_shadow(seen, (frame.left, frame.right, frame.top, frame.bottom))
}

/// Dialogs, and windows that cannot change size, are left to float.
fn wants_to_float(window: &X11Surface) -> bool {
    let (min, max) = (window.min_size(), window.max_size());
    is_dialog(window) || min.is_some() && min == max
}

impl Knead {
    /// Wait for the first X11 app.
    pub fn listen_for_x11(&mut self) {
        if std::env::var_os("KNEAD_X11").is_some_and(|v| v == "0") || !has_xwayland() {
            return;
        }
        let dir = "/tmp/.X11-unix";
        if fs::create_dir(dir).is_ok() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o1777));
        }
        // The same one again, since running apps have been told about it.
        let known = self.x11.display.into_iter();
        let found = known.chain(0..33).find_map(|n| Some((n, claim(n)?)));
        let Some((display, listener)) = found else {
            return warn!("no display number is free, so X11 apps cannot open");
        };
        let source = Generic::new(listener, Interest::READ, Mode::Level);
        let added = self
            .handle
            .insert_source(source, move |_, listener, state| {
                state.watch.woke(crate::slow::Why::X11);
                state.x11.listening = None;
                state.start_xwayland(display, listener);
                Ok(PostAction::Remove)
            });
        match added {
            Ok(token) => {
                self.x11.listening = Some(token);
                self.x11.display = Some(display);
            }
            Err(error) => {
                give_up(display);
                warn!("X11 apps cannot open: {error}");
            }
        }
    }

    fn start_xwayland(&mut self, number: u32, waiting: &UnixListener) {
        info!("starting Xwayland on :{number}");
        // It makes a new socket. The app that is already waiting is on the old
        // one, so that is handed over too.
        give_up(number);
        let fd = waiting.as_raw_fd();
        // SAFETY: this only lets the new process inherit the socket.
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        let spawned = XWayland::spawn(
            &self.display,
            number,
            std::iter::empty::<(String, String)>(),
            [
                "-listenfd".to_owned(),
                fd.to_string(),
                "-dpi".to_owned(),
                self.x11_dpi().to_string(),
            ],
            false,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        );
        // SAFETY: as above, the other way round.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        let (server, client) = match spawned {
            Ok(both) => both,
            Err(error) => return warn!("Xwayland did not start: {error}"),
        };
        let added = self.handle.insert_source(server, move |event, (), state| {
            state.watch.woke(crate::slow::Why::X11);
            match event {
                XWaylandEvent::Ready { x11_socket, .. } => {
                    let handle = state.handle.clone();
                    let started =
                        X11Wm::start_wm(handle, &state.display, x11_socket, client.clone());
                    match started {
                        Ok(wm) => {
                            state.x11.wm = Some(wm);
                            state.x11.client = Some(client.clone());
                            state.scale_x11();
                            state.end_idle_xwayland();
                        }
                        Err(error) => warn!("X11 apps cannot be managed: {error}"),
                    }
                }
                XWaylandEvent::Error => warn!("Xwayland stopped while starting"),
            }
        });
        self.x11.server = added.ok();
    }

    /// X11 apps know only one scale. The largest is sharp everywhere.
    fn largest_scale(&self) -> f64 {
        let others = self.others.iter();
        let others = others.map(|m| m.output.current_scale().fractional_scale());
        others.fold(self.scale(), f64::max)
    }

    fn x11_dpi(&self) -> i32 {
        (96.0 * self.largest_scale()).round() as i32
    }

    /// X11 apps draw in the screen's own pixels, so that they stay sharp. They
    /// are told to make everything larger instead.
    pub fn scale_x11(&mut self) {
        let Some(client) = self.x11.client.clone() else {
            return;
        };
        self.client_compositor_state(&client)
            .set_client_scale(self.largest_scale());
        let dpi = self.x11_dpi();
        if let Some(wm) = &mut self.x11.wm {
            let settings = [("Xft/DPI".to_owned(), Value::Integer(dpi * 1024))];
            if let Err(error) = wm.set_xsettings(settings.into_iter()) {
                warn!("X11 text size: {error}");
            }
        }
        if let Some(display) = self.x11.display {
            // Xwayland may be waiting for an answer from this thread.
            std::thread::spawn(move || write_dpi(display, dpi));
        }
    }

    /// With no X11 windows left, end Xwayland once no app is connected. Some
    /// apps go on without a window, so ask again now and then.
    fn end_idle_xwayland(&mut self) {
        if self.x11.leaving.is_some() {
            return;
        }
        let mut wait = Duration::from_secs(5);
        self.x11.leaving = self.timer(wait, move |state| {
            let has_window = state.windows.values().any(Window::is_x11);
            let (Some(display), false) = (state.x11.display, has_window) else {
                state.x11.leaving = None;
                return TimeoutAction::Drop;
            };
            let (send, count) = channel::channel();
            std::thread::spawn(move || send.send(count_apps(display)));
            let _ = state.handle.insert_source(count, move |event, (), state| {
                state.watch.woke(crate::slow::Why::X11);
                if let channel::Event::Msg(Some(0)) = event {
                    stop_xwayland(display);
                }
            });
            wait = (wait * 2).min(Duration::from_secs(120));
            TimeoutAction::ToDuration(wait)
        });
    }

    /// Take the socket away when Knead leaves.
    pub fn end_x11(&mut self) {
        if self.x11.listening.take().is_some()
            && let Some(display) = self.x11.display
        {
            give_up(display);
        }
        if let Some(token) = self.x11.server.take() {
            self.handle.remove(token);
        }
    }

    fn floats(&self, id: WindowId) -> bool {
        let others = self.others.iter().map(|m| &m.world);
        others.chain([&self.world]).any(|w| w.is_floating(id))
    }

    fn id_of_x11(&self, window: &X11Surface) -> Option<WindowId> {
        let found = self
            .windows
            .iter()
            .find(|(_, w)| w.x11_surface() == Some(window));
        found.map(|(id, _)| *id)
    }

    /// Put an X11 window where the layout says. It has to know its real place,
    /// because it opens its menus from there.
    pub fn configure_x11(&self, id: WindowId, window: &X11Surface, rect: Rect) {
        let fullscreen = self.world.is_fullscreen(id);
        let border = if fullscreen { 0.0 } else { self.border_of(id) };
        let size = Self::content_size(rect, border);
        let at = (
            (self.place.x + rect.x + border).round() as i32,
            (self.place.y + rect.y + border).round() as i32,
        );
        let wanted = whole_window(window, Rectangle::new(at.into(), size.into()));
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            if window.is_fullscreen() != fullscreen {
                window.set_fullscreen(fullscreen)?;
            }
            let focused = self.world.focused() == Some(id) && self.is_active();
            if window.is_activated() != focused {
                window.set_activated(focused)?;
            }
            if window.last_configure() != wanted {
                window.configure(wanted)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            warn!("X11 window: {error}");
        }
    }

    /// X11 finds the window below the pointer by its own order.
    pub fn raise_x11(&mut self, window: &X11Surface) {
        if let Some(wm) = &mut self.x11.wm {
            let _ = wm.raise_window(window);
            for loose in &self.x11.loose {
                if let Some(loose) = loose.x11_surface() {
                    let _ = wm.raise_window(loose);
                }
            }
        }
    }

    /// Show an X11 window that has drawn something.
    pub fn show_x11(&mut self, at: usize) {
        let window = self.waiting.swap_remove(at);
        let Some(surface) = window.x11_surface().cloned() else {
            return;
        };
        let size = surface.geometry().size;
        let ruling = self.ruling(&window);
        let border = 2.0 * ruling.border.unwrap_or(self.world.look.border);
        let float = ruling.floats().unwrap_or_else(|| wants_to_float(&surface));
        let asked = ruling.size;
        let (w, h) = asked.unwrap_or((f64::from(size.w), f64::from(size.h)));
        let float = float.then_some((w + border, h + border));
        self.show_window(window, float);
        // How many games start.
        if surface.is_fullscreen() {
            self.x11_fullscreen(&surface, true);
        }
    }

    fn suggest_size(&self, window: &X11Surface) {
        let size = if wants_to_float(window) {
            window.last_configure().size
        } else {
            Self::content_size(self.world.next_size(), self.world.look.border).into()
        };
        let area = self.world.area();
        let at = (
            (self.place.x + area.x).round() as i32,
            (self.place.y + area.y).round() as i32,
        );
        let mut wanted = Rectangle::new(at.into(), size);
        // A floating window asked for its size, shadow and all.
        if !wants_to_float(window) {
            wanted = whole_window(window, wanted);
        }
        let _ = window.configure(wanted);
    }

    /// What the pointer is given. Things can be dropped on X11 windows, but
    /// not on their menus.
    pub fn target(&self, surface: WlSurface) -> Under {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let window = self.id_of(&root).and_then(|id| self.windows.get(&id));
        let x11 = window.and_then(|w| w.x11_surface().cloned());
        Under { surface, x11 }
    }

    pub fn is_loose_x11(&self, root: &WlSurface) -> bool {
        let same = |w: &Window| w.wl_surface().as_deref() == Some(root);
        self.x11.loose.iter().any(same)
    }

    fn loose_shown(&self) -> impl DoubleEndedIterator<Item = (&Window, &X11Surface)> {
        let hidden = self.world.zoomed();
        let loose = self.x11.loose.iter().filter(move |_| !hidden);
        loose.filter_map(|w| Some((w, w.x11_surface()?)))
    }

    /// Menus and tooltips, front to back.
    pub fn draw_loose_x11(&self, items: &mut Vec<Item>) {
        for (window, surface) in self.loose_shown().rev() {
            let Some(content) = window.wl_surface() else {
                continue;
            };
            let place = surface.last_configure();
            let mut rect = place.to_f64();
            rect.loc -= self.corner();
            items.push(Item::Window(Drawn {
                key: LOOSE | u64::from(surface.window_id()),
                surface: Some(content.into_owned()),
                rect,
                geometry: Rectangle::from_size(place.size),
                stretch: false,
                alpha: 1.0,
                border: None,
                lifted: true,
                frame_scale: 1.0,
                opacity: 1.0,
                rounding: None,
                shadow: true,
                blur: false,
            }));
        }
    }

    pub fn loose_x11_under(&self, at: Point<f64, Logical>) -> Option<Hit> {
        self.loose_shown().rev().find_map(|(window, surface)| {
            let corner = surface.last_configure().loc.to_f64() - self.corner();
            let (found, offset) = window.surface_under(at - corner, WindowSurfaceType::ALL)?;
            Some(Hit::Layer(found, offset.to_f64() + corner))
        })
    }

    pub fn release_loose_x11(&self, time: Duration) {
        for (window, _) in self.loose_shown() {
            window.send_frame(&self.output, time, None, |_, _| Some(self.output.clone()));
        }
    }

    fn x11_mouse(&mut self, window: &X11Surface, mouse: impl FnOnce(WindowId) -> Mouse) {
        let (Some(id), Some(pointer)) = (self.id_of_x11(window), self.seat.get_pointer()) else {
            return;
        };
        // Only believe it while a button is held on that window.
        let held = pointer.grab_start_data().and_then(|start| start.focus);
        if held.is_some_and(|(s, _)| window.wl_surface() == Some(s.surface)) {
            self.take_mouse(id, mouse(id));
        }
    }

    fn x11_fullscreen(&mut self, window: &X11Surface, on: bool) {
        let Some(id) = self.id_of_x11(window) else {
            // Not open yet, so this is how it wants to start.
            let _ = window.set_fullscreen(on);
            return;
        };
        let Some(screen) = self.screen_of(id) else {
            return;
        };
        self.on(&screen, |state| {
            if state.world.is_fullscreen(id) != on && state.world.focused() == Some(id) {
                let _ = state.act(&Action::Fullscreen);
            }
        });
    }

    fn forget_x11(&mut self, window: &X11Surface) {
        let is = |w: &Window| w.x11_surface() == Some(window);
        self.waiting.retain(|w| !is(w));
        let count = self.x11.loose.len();
        self.x11.loose.retain(|w| !is(w));
        if count != self.x11.loose.len() {
            self.queue_redraw();
            self.repoint();
        }
        if let Some(id) = self.id_of_x11(window) {
            self.hide_window(id);
            if !self.windows.values().any(Window::is_x11) {
                self.end_idle_xwayland();
            }
        }
    }
}

fn has_xwayland() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| dir.join("Xwayland").is_file())
}

impl XWaylandShellHandler for Knead {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }
}

impl XwmHandler for Knead {
    fn xwm_state(&mut self, _: XwmId) -> &mut X11Wm {
        self.x11
            .wm
            .as_mut()
            .expect("events only come from a running X11 connection")
    }

    fn new_window(&mut self, _: XwmId, _: X11Surface) {}
    fn new_override_redirect_window(&mut self, _: XwmId, _: X11Surface) {}

    fn map_window_request(&mut self, _: XwmId, window: X11Surface) {
        self.suggest_size(&window);
        if let Err(error) = window.set_mapped(true) {
            return warn!("X11 window: {error}");
        }
        // It is shown once it has drawn something.
        self.waiting.push(Window::new_x11_window(window));
    }

    fn mapped_override_redirect_window(&mut self, _: XwmId, window: X11Surface) {
        self.x11.loose.push(Window::new_x11_window(window));
        self.queue_redraw();
    }

    fn unmapped_window(&mut self, _: XwmId, window: X11Surface) {
        self.forget_x11(&window);
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, _: XwmId, window: X11Surface) {
        self.forget_x11(&window);
    }

    fn configure_request(
        &mut self,
        _: XwmId,
        window: X11Surface,
        _: Option<i32>,
        _: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _: Option<Reorder>,
    ) {
        let mut place = window.last_configure();
        let wanted = (
            w.map_or(place.size.w, |w| w as i32),
            h.map_or(place.size.h, |h| h as i32),
        );
        match self.id_of_x11(&window) {
            Some(id) if self.floats(id) => {
                let more = (wanted.0 - place.size.w, wanted.1 - place.size.h);
                let (dx, dy) = (f64::from(more.0), f64::from(more.1));
                let screen = self.screen_of(id).unwrap_or_default();
                self.on(&screen, |state| {
                    state.world.resize_edge(id, dx, dy, false, false);
                    state.changed();
                });
            }
            // The layout decides, and the app is told so.
            Some(_) => {
                let _ = window.configure(None);
            }
            None => {
                place.size = wanted.into();
                let _ = window.configure(place);
            }
        }
    }

    fn configure_notify(
        &mut self,
        _: XwmId,
        window: X11Surface,
        _: Rectangle<i32, Logical>,
        _: Option<u32>,
    ) {
        if window.is_override_redirect() {
            self.queue_redraw();
        }
    }

    fn property_notify(&mut self, _: XwmId, window: X11Surface, property: WmWindowProperty) {
        let Some(id) = self.id_of_x11(&window) else {
            return;
        };
        match property {
            WmWindowProperty::Title | WmWindowProperty::Class => self.retitled(id),
            WmWindowProperty::FrameExtents => {
                let screen = self.screen_of(id).unwrap_or_default();
                self.on(&screen, Self::changed);
            }
            _ => {}
        }
    }

    fn fullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_fullscreen(&window, true);
    }

    fn unfullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.x11_fullscreen(&window, false);
    }

    fn resize_request(&mut self, _: XwmId, window: X11Surface, _: u32, edge: ResizeEdge) {
        let left = matches!(
            edge,
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft
        );
        let top = matches!(
            edge,
            ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight
        );
        self.x11_mouse(&window, |id| Mouse::Resize { id, left, top });
    }

    fn move_request(&mut self, _: XwmId, window: X11Surface, _: u32) {
        self.x11_mouse(&window, |_| Mouse::Drag);
    }

    /// The clipboard is for the app being used, as on Wayland.
    fn allow_selection_access(&mut self, _: XwmId, _: SelectionTarget) -> bool {
        let focused = self.world.focused().and_then(|id| self.windows.get(&id));
        !self.locked() && focused.is_some_and(|w| w.x11_surface().is_some())
    }

    fn send_selection(&mut self, _: XwmId, which: SelectionTarget, kind: String, fd: OwnedFd) {
        let sent = match which {
            SelectionTarget::Clipboard => {
                request_data_device_client_selection(&self.seat, kind, fd)
                    .map_err(|e| e.to_string())
            }
            SelectionTarget::Primary => {
                request_primary_client_selection(&self.seat, kind, fd).map_err(|e| e.to_string())
            }
        };
        if let Err(error) = sent {
            warn!("clipboard to X11: {error}");
        }
    }

    fn new_selection(&mut self, _: XwmId, which: SelectionTarget, kinds: Vec<String>) {
        match which {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display, &self.seat, kinds, ());
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display, &self.seat, kinds, ());
            }
        }
    }

    fn cleared_selection(&mut self, _: XwmId, which: SelectionTarget) {
        match which {
            SelectionTarget::Clipboard
                if current_data_device_selection_userdata(&self.seat).is_some() =>
            {
                clear_data_device_selection(&self.display, &self.seat);
            }
            SelectionTarget::Primary
                if current_primary_selection_userdata(&self.seat).is_some() =>
            {
                clear_primary_selection(&self.display, &self.seat);
            }
            _ => {}
        }
    }

    /// The last X11 app has gone, or Xwayland crashed.
    fn disconnected(&mut self, _: XwmId) {
        info!("Xwayland has left");
        self.x11.wm = None;
        self.x11.client = None;
        if let Some(token) = self.x11.leaving.take() {
            self.handle.remove(token);
        }
        self.x11.loose.clear();
        self.waiting.retain(|w| !w.is_x11());
        let theirs = self.windows.iter().filter(|(_, w)| w.is_x11());
        let theirs: Vec<_> = theirs.map(|(id, _)| *id).collect();
        for id in theirs {
            self.hide_window(id);
        }
        if let Some(token) = self.x11.server.take() {
            self.handle.remove(token);
        }
        // Not from in here: the old socket goes with the source just removed.
        self.handle.insert_idle(Self::listen_for_x11);
    }
}

#[cfg(test)]
mod tests {
    use super::with_shadow;
    use smithay::utils::Rectangle;

    #[test]
    fn a_shadow_is_added_around_what_is_seen() {
        let seen = Rectangle::new((100, 50).into(), (300, 200).into());
        assert_eq!(with_shadow(seen, (0, 0, 0, 0)), seen);
        let whole = Rectangle::new((80, 40).into(), (350, 240).into());
        assert_eq!(with_shadow(seen, (20, 30, 10, 30)), whole);
    }
}
