//! What Knead does when an app asks for something over Wayland.

use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    },
    desktop::{
        PopupGrab, PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        find_popup_root_surface, get_popup_toplevel_coords,
    },
    input::{
        Seat, SeatHandler, SeatState,
        dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source},
        pointer::{CursorIcon, CursorImageStatus, Focus},
    },
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as Decoration,
            shell::server::xdg_toplevel::{self, ResizeEdge},
        },
        wayland_server::{
            Client as WlClient, Resource,
            protocol::{
                wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
            },
        },
    },
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, get_parent,
            is_sync_subsurface, with_states,
        },
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        fractional_scale::FractionalScaleHandler,
        output::OutputHandler,
        seat::WaylandFocus,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
            },
            ext_data_control,
            primary_selection::{
                PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
            },
            wlr_data_control,
        },
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState, decoration::XdgDecorationHandler,
        },
        shm::{ShmHandler, ShmState},
    },
    xwayland::XWaylandClientData,
};

use knead_core::Action;

use crate::{
    focus::{Focus as KeyFocus, Under},
    input::Mouse,
    state::{Client, Knead, set, set_tiled},
};

// Surfaces and buffers

impl CompositorHandler for Knead {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a WlClient) -> &'a CompositorClientState {
        if let Some(xwayland) = client.get_data::<XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        &client
            .get_data::<Client>()
            .expect("every other client is added with this data")
            .compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        let is_x11 = surface
            .client()
            .is_some_and(|c| c.get_data::<XWaylandClientData>().is_some());
        if !is_x11 {
            with_states(surface, |states| self.suggest_scale(surface, states));
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        crate::colour::commit(surface);
        if is_sync_subsurface(surface) {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.popups.commit(surface);
        self.on_screen_of(&root.clone(), |state| state.committed(&root));
    }
}

impl Knead {
    fn committed(&mut self, root: &WlSurface) {
        if let Some(popup) = self.popups.find_popup(root) {
            match popup {
                PopupKind::Xdg(popup) if !popup.is_initial_configure_sent() => {
                    let _ = popup.send_configure();
                }
                PopupKind::Xdg(_) => {}
                PopupKind::InputMethod(popup) => self.place_choices(&popup),
            }
            self.queue_redraw();
            return;
        }
        if let Some(id) = self.id_of(root) {
            let window = self.windows[&id].clone();
            window.on_commit();
            if has_content(root) {
                self.window_drew(id);
                let shown = |p: &knead_core::Placed| p.id == id;
                if self.world.visible().iter().any(shown) || self.previewed().iter().any(shown) {
                    self.queue_redraw();
                }
            } else if let Some(window) = self.hide_window(id) {
                self.waiting.push(window);
            }
            return;
        }
        if self.is_loose_x11(root) {
            self.on_each(Self::queue_redraw);
            return;
        }
        if matches!(&self.cursor, CursorImageStatus::Surface(s) if s == root) {
            self.queue_redraw();
            return;
        }
        if self.lock_surface().as_ref() == Some(root) {
            self.queue_redraw();
            return;
        }
        if self.carrying.as_ref().and_then(Option::as_ref) == Some(root) {
            self.queue_redraw();
            return;
        }
        if self.commit_layer(root) {
            return;
        }
        let waiting = self
            .waiting
            .iter()
            .position(|w| w.wl_surface().as_deref() == Some(root));
        if let Some(at) = waiting {
            self.prepare(at, root);
        }
    }

    /// A window that is not on screen yet: suggest a size first, then show it
    /// once it has drawn something.
    fn prepare(&mut self, at: usize, root: &WlSurface) {
        let window = self.waiting[at].clone();
        if window.is_x11() {
            if has_content(root) {
                window.on_commit();
                self.show_x11(at);
            }
            return;
        }
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let ruling = self.ruling(&window);
        let float = ruling
            .floats()
            .unwrap_or_else(|| wants_to_float(toplevel, self.world.area()));
        let asked = ruling.size.filter(|_| float);
        let border = ruling.border.unwrap_or(self.world.look.border);
        let full = toplevel
            .with_pending_state(|state| state.states.contains(xdg_toplevel::State::Fullscreen));
        if !toplevel.is_initial_configure_sent() {
            let size = if full {
                self.screen_size().to_i32_round()
            } else if let Some((w, h)) = asked {
                (w.round() as i32, h.round() as i32).into()
            } else {
                Size::from(Self::content_size(self.world.next_size(), border))
            };
            toplevel.with_pending_state(|state| {
                state.size = (full || !float || asked.is_some()).then_some(size);
                state.states.set(xdg_toplevel::State::Activated);
                set_tiled(state, !float);
            });
            toplevel.send_configure();
        } else if has_content(root) {
            window.on_commit();
            let window = self.waiting.swap_remove(at);
            let size = window.geometry().size;
            let border = 2.0 * border;
            let (w, h) = asked.unwrap_or((f64::from(size.w), f64::from(size.h)));
            let float = float.then_some((w + border, h + border));
            let surface = toplevel.clone();
            self.show_window(window, float);
            if full {
                self.set_fullscreen(&surface, true);
            }
        }
    }
}

fn has_content(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

/// Dialogs, and windows that cannot change size or fill the screen, are left
/// to float.
fn wants_to_float(toplevel: &ToplevelSurface, area: knead_core::Rect) -> bool {
    toplevel.parent().is_some()
        || with_states(toplevel.wl_surface(), |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let (min, max) = (cached.current().min_size, cached.current().max_size);
            let small = f64::from(max.w) < area.w && f64::from(max.h) < area.h;
            max.w > 0 && max.h > 0 && (min == max || small)
        })
}

impl BufferHandler for Knead {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl ShmHandler for Knead {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl DmabufHandler for Knead {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        if self.gfx.import_dmabuf(&buffer) {
            let _ = notifier.successful::<Self>();
        } else {
            notifier.failed();
        }
    }
}

// Windows and popups

impl XdgShellHandler for Knead {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.waiting.push(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.waiting.retain(|w| w.toplevel() != Some(&surface));
        if let Some(id) = self.id_of(surface.wl_surface()) {
            self.hide_window(id);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        self.set_fullscreen(&surface, true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.set_fullscreen(&surface, false);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.id_of(surface.wl_surface()) {
            self.retitled(id);
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.scripts.dirty = true;
        if let Some(id) = self.id_of(surface.wl_surface()) {
            self.redress(id);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _: WlSeat, serial: Serial) {
        self.mouse_request(&surface, serial, |_| Mouse::Drag);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        let (left, top) = match edges {
            ResizeEdge::TopLeft => (true, true),
            ResizeEdge::Left | ResizeEdge::BottomLeft => (true, false),
            ResizeEdge::Top | ResizeEdge::TopRight => (false, true),
            _ => (false, false),
        };
        self.mouse_request(&surface, serial, |id| Mouse::Resize { id, left, top });
    }

    fn new_popup(&mut self, surface: PopupSurface, _: PositionerState) {
        self.keep_on_screen(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn popup_destroyed(&mut self, _: PopupSurface) {
        self.queue_redraw();
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.keep_on_screen(&surface);
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let kind = PopupKind::Xdg(surface);
        let (Some(seat), Ok(root)) = (Seat::from_resource(&seat), find_popup_root_surface(&kind))
        else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root.into(), kind, &seat, serial) else {
            return;
        };
        self.start_popup_grab(&seat, &mut grab, serial);
    }
}

impl Knead {
    /// A window has a new title, which its tab or the overview may show.
    pub fn retitled(&mut self, id: knead_core::WindowId) {
        self.scripts.dirty = true;
        self.redress(id);
        let Some(screen) = self.screen_of(id) else {
            return;
        };
        self.on(&screen, |state| {
            let spaces = state.world.state();
            let mut windows = spaces.iter().flat_map(|s| &s.windows);
            if state.world.zoomed() || windows.any(|w| w.stack.contains(&id)) {
                state.queue_redraw();
            }
        });
    }

    fn set_fullscreen(&mut self, surface: &ToplevelSurface, on: bool) {
        let Some(id) = self.id_of(surface.wl_surface()) else {
            // Not open yet, so this is how it wants to start.
            surface.with_pending_state(|state| {
                set(state, xdg_toplevel::State::Fullscreen, on);
            });
            return;
        };
        self.on_screen_of(surface.wl_surface(), |state| {
            if state.world.is_fullscreen(id) != on && state.world.focused() == Some(id) {
                let _ = state.act(&Action::Fullscreen);
            }
        });
    }

    pub fn show_cursor(&mut self, image: CursorImageStatus) {
        self.gfx.set_cursor(match &image {
            CursorImageStatus::Hidden => None,
            CursorImageStatus::Named(icon) => Some(*icon),
            // In a window, only the desktop outside can draw the pointer.
            CursorImageStatus::Surface(_) => Some(CursorIcon::Default),
        });
        self.cursor = image;
        if self.gfx.draws_pointer() {
            self.queue_redraw();
        }
    }

    /// An app asked to be moved or resized. Only believe it if it is replying
    /// to a button that is still held on it.
    fn mouse_request(
        &mut self,
        surface: &ToplevelSurface,
        serial: Serial,
        mouse: impl FnOnce(knead_core::WindowId) -> Mouse,
    ) {
        let asked = self.id_of(surface.wl_surface());
        let (Some(id), Some(pointer)) = (asked, self.seat.get_pointer()) else {
            return;
        };
        let theirs = pointer.has_grab(serial)
            && pointer
                .grab_start_data()
                .and_then(|start| start.focus)
                .is_some_and(|(s, _)| s.surface.id().same_client_as(&surface.wl_surface().id()));
        if theirs {
            return self.take_mouse(id, mouse(id));
        }
        let touch = self.seat.get_touch().filter(|t| t.has_grab(serial));
        let start = touch.and_then(|t| t.grab_start_data());
        let start = start.and_then(|s| s.focus);
        let ours = surface.wl_surface().id();
        let theirs = |under: &crate::focus::Under| under.surface.id().same_client_as(&ours);
        if start.is_some_and(|(s, _)| theirs(&s)) {
            self.finger_takes(id, mouse);
        } else {
            self.pen_takes(serial, id, theirs, mouse);
        }
    }

    fn start_popup_grab(&mut self, seat: &Seat<Self>, grab: &mut PopupGrab<Self>, serial: Serial) {
        let before = grab.previous_serial().unwrap_or(serial);
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed() && !(keyboard.has_grab(serial) || keyboard.has_grab(before)) {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(before)) {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(grab), serial, Focus::Keep);
        }
        // Fingers are not held, so they can also reach what is beside it.
        self.touch.menu = Some(grab.clone());
    }

    pub fn keep_on_screen(&mut self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        if let Ok(root) = find_popup_root_surface(&kind) {
            self.on_screen_of(&root, |state| state.fit_popup(popup, &kind, &root));
        }
    }

    fn fit_popup(&self, popup: &PopupSurface, kind: &PopupKind, root: &WlSurface) {
        let window = self.id_of(root).and_then(|id| self.world.target(id));
        let Some(origin) = self
            .layer_origin(root)
            .or_else(|| window.map(|r| (r.x.round() as i32, r.y.round() as i32).into()))
        else {
            return;
        };
        let Some(mode) = self.output.current_mode() else {
            return;
        };
        let size = mode.size.to_f64().to_logical(self.scale()).to_i32_round();
        let mut screen = Rectangle::from_size(size);
        screen.loc -= get_popup_toplevel_coords(kind);
        screen.loc -= origin;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(screen);
        });
    }
}

impl XdgDecorationHandler for Knead {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Decoration::ServerSide);
        });
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _: Decoration) {
        self.unset_mode(toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Decoration::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn decoration_destroyed(&mut self, _: ToplevelSurface) {}
}

impl FractionalScaleHandler for Knead {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        with_states(&surface, |states| self.suggest_scale(&surface, states));
    }
}

impl OutputHandler for Knead {}

// Input, clipboard and drag and drop

impl SeatHandler for Knead {
    type KeyboardFocus = KeyFocus;
    type PointerFocus = Under;
    type TouchFocus = Under;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
        self.show_cursor(image);
    }

    fn led_state_changed(&mut self, _: &Seat<Self>, lights: smithay::input::keyboard::LedState) {
        self.show_lights(lights);
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyFocus>) {
        let surface = focused.and_then(WaylandFocus::wl_surface);
        let client = surface.and_then(|s| self.display.get_client(s.id()).ok());
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
    }
}

impl SelectionHandler for Knead {
    type SelectionUserData = ();

    /// Something was copied in a Wayland app, so X11 apps may want it.
    fn new_selection(
        &mut self,
        which: SelectionTarget,
        source: Option<SelectionSource>,
        _: Seat<Self>,
    ) {
        if let Some(wm) = &mut self.x11.wm
            && let Err(error) = wm.new_selection(which, source.map(|s| s.mime_types()))
        {
            tracing::warn!("clipboard to X11: {error}");
        }
    }

    /// A Wayland app wants what was copied in an X11 one.
    fn send_selection(
        &mut self,
        which: SelectionTarget,
        kind: String,
        fd: std::os::fd::OwnedFd,
        _: Seat<Self>,
        (): &(),
    ) {
        if let Some(wm) = &mut self.x11.wm
            && let Err(error) = wm.send_selection(which, kind, fd)
        {
            tracing::warn!("clipboard from X11: {error}");
        }
    }
}

impl DataDeviceHandler for Knead {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device
    }
}

impl PrimarySelectionHandler for Knead {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary
    }
}

impl ext_data_control::DataControlHandler for Knead {
    fn data_control_state(&mut self) -> &mut ext_data_control::DataControlState {
        &mut self.ext_control
    }
}

impl wlr_data_control::DataControlHandler for Knead {
    fn data_control_state(&mut self) -> &mut wlr_data_control::DataControlState {
        &mut self.wlr_control
    }
}

impl DndGrabHandler for Knead {
    fn dropped(
        &mut self,
        _: Option<DndTarget<'_, Self>>,
        _: bool,
        _: Seat<Self>,
        _: Point<f64, Logical>,
    ) {
        self.carrying = None;
        self.queue_redraw();
    }

    fn cancelled(&mut self, _: Seat<Self>, _: Point<f64, Logical>) {
        self.carrying = None;
        self.queue_redraw();
    }
}

impl WaylandDndGrabHandler for Knead {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        kind: GrabType,
    ) {
        let start = seat
            .get_pointer()
            .and_then(|pointer| Some((pointer.grab_start_data()?, pointer)));
        match (kind, start) {
            (GrabType::Pointer, Some((start, pointer))) => {
                let grab = DnDGrab::new_pointer(&self.display, start, source, seat);
                pointer.set_grab(self, grab, serial, Focus::Keep);
                self.carrying = Some(icon);
                self.queue_redraw();
            }
            (GrabType::Touch, _) => {
                let touch = seat.get_touch();
                let Some((touch, start)) =
                    touch.and_then(|t| Some((t.clone(), t.grab_start_data()?)))
                else {
                    return source.cancel();
                };
                self.pointer_at = start.location - self.corner();
                let grab = DnDGrab::new_touch(&self.display, start, source, seat);
                touch.set_grab(self, grab, serial);
                self.carrying = Some(icon);
                self.queue_redraw();
            }
            _ => source.cancel(),
        }
    }
}

smithay::delegate_dispatch2!(Knead);
