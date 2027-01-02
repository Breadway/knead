use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    os::unix::fs::FileExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use knead_core::{
    Action, Rect, WindowId, WorkspaceRef, World,
    config::{Bind, Look},
    world::Opening,
};
use knead_ipc::Stats;
use knead_render::{Blur, Display as Canvas, Effects, Hidden as Unseen, Nested, Shadow};
use smithay::{
    backend::winit::WinitEvent,
    desktop::{
        PopupManager, Window, WindowSurfaceType, layer_map_for_output,
        utils::{send_frames_surface_tree, under_from_surface_tree, with_surfaces_surface_tree},
    },
    input::{Seat, SeatState, pointer::CursorImageStatus},
    output::{Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, LoopSignal, Mode as Trigger, PostAction,
            RegistrationToken, channel,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason, GlobalId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER, Transform},
    wayland::{
        compositor::{CompositorClientState, CompositorState, SurfaceData, send_surface_state},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufFeedbackBuilder, DmabufState},
        fractional_scale::{FractionalScaleManagerState, with_fractional_scale},
        image_capture_source::{ImageCaptureSourceState, OutputCaptureSourceState},
        image_copy_capture::ImageCopyCaptureState,
        output::OutputManagerState,
        seat::WaylandFocus,
        selection::{
            data_device::DataDeviceState, ext_data_control,
            primary_selection::PrimarySelectionState, wlr_data_control,
        },
        session_lock::SessionLockManagerState,
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::{ToplevelSurface, XdgShellState, decoration::XdgDecorationState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xwayland_shell::XWaylandShellState,
    },
};
use tracing::{info, warn};

use crate::slow::{Laps, Why};
use crate::{
    agents::{Desk, Hidden, News, Plan, control_socket, socket_name},
    aim::Aim,
    asks::Asks,
    away::Away,
    capture::Capture,
    desk::{Frames, Monitor},
    focus::Focus,
    input::Held,
    ipc::IpcServer,
    layers::Layers,
    lock::Lock,
    monitors,
    night::Night,
    sandbox::trusted,
    scenes::Restoring,
    scripts::Scripts,
    share::Sharing,
    tty::Tty,
    typing::Typing,
    wallpaper::Wall,
    x11::X11,
};

/// How long to wait before telling apps to carry on when there was nothing
/// new to draw, and so no refresh to pace them.
const FRAME: Duration = Duration::from_micros(16_667);

/// What the pointer is over.
#[derive(Debug, Clone)]
pub enum Hit {
    /// A window, and the surface inside it with the position of its corner.
    Window(WindowId, Option<(WlSurface, Point<f64, Logical>)>),
    /// A window that is only a picture: in a corner, or in the overview.
    Picture(WindowId),
    Tab(WindowId),
    /// A bar, wallpaper or panel, with the position of its corner.
    Layer(WlSurface, Point<f64, Logical>),
    /// An empty part of a workspace in the overview.
    Workspace(usize),
}

/// Where a Knead runs.
pub enum Home {
    /// In a window on another desktop.
    Window,
    /// On a console, with the screens to itself.
    Console,
    /// Inside the user's Knead, where no screen shows it.
    Hidden(Plan, channel::Sender<News>),
}

impl Home {
    pub fn of(on_console: bool) -> Self {
        if on_console {
            Self::Console
        } else {
            Self::Window
        }
    }
}

pub struct Knead {
    pub display: DisplayHandle,
    pub handle: LoopHandle<'static, Knead>,
    pub signal: LoopSignal,
    started: Instant,
    pub socket: OsString,
    ipc: IpcServer,

    /// Set for a desktop made for an agent or a script.
    pub hidden: Option<Hidden>,
    /// The ones made here.
    pub desks: Vec<Desk>,
    /// The one of them that the user is in.
    pub visit: Option<crate::visit::Visit>,

    pub world: World,
    pub windows: HashMap<WindowId, Window>,
    pub rules: knead_core::rules::Rules,
    /// The ones that rules have drawn differently.
    pub drawn: HashMap<WindowId, crate::rules::Drawn>,
    /// Windows that exist but have not shown anything yet.
    pub waiting: Vec<Window>,
    /// The names of workspaces as last written down, once they were read.
    pub names: Option<crate::names::Names>,
    /// The named workspaces that the rules had last.
    pub places: Vec<String>,
    next_id: u64,
    pub binds: Vec<Bind>,
    pub scripts: Scripts,
    pub layers: Layers,
    pub lock: Lock,
    pub wall: Wall,
    pub x11: X11,
    pub xwayland_shell: XWaylandShellState,
    /// A workspace shown small in the panel, and where in the panel.
    pub preview_of: Option<(usize, Rect)>,
    /// The mouse is where a hidden bar would be.
    pub at_bar: bool,
    /// An app has something in the mouse's hand, and perhaps a picture of it.
    pub carrying: Option<Option<WlSurface>>,
    pub restoring: Vec<Restoring>,
    pub memory: crate::session::Memory,
    pub capture: Capture,
    pub sharing: Sharing,
    /// Asked for over the socket, until the config is next loaded.
    pub monitor_overrides: Vec<serde_json::Value>,
    pub away: Away,
    pub aim: Aim,
    pub asks: Asks,
    pub night: Night,
    pub typing: Typing,
    pub subscribers: Vec<std::os::unix::net::UnixStream>,
    pub last_told: serde_json::Value,

    pub gfx: Canvas,
    /// Set when Knead has a console and a real screen of its own.
    pub tty: Option<Tty>,
    /// What the pointer looks like.
    pub cursor: CursorImageStatus,
    pub output: Output,
    pub global: GlobalId,
    /// The screens that are not the current one.
    pub others: Vec<Monitor>,
    /// The screen the user is on, while something is done on another.
    pub active: Option<String>,
    pub refocus_later: bool,
    pub repoint_later: bool,
    /// Where the current screen is on the desk.
    pub place: Rect,
    pub frames: Frames,
    pub lid_closed: bool,

    pub seat: Seat<Knead>,
    pub held: Held,
    pub touch: crate::touch::Touch,
    pub pen: crate::pen::Pen,
    _pens: smithay::wayland::tablet_manager::TabletManagerState,
    pub turning: crate::turn::Turning,
    pub keys: crate::keys::Keys,
    /// This is only the login screen: see `main::login`.
    pub login: bool,
    pub pointer_at: Point<f64, Logical>,
    pub stats: Stats,
    pub watch: crate::slow::Watch,
    pub apart: crate::apart::Apart,
    timed_frames: u32,
    first_frame: bool,
    battery_saver: bool,

    pub compositor: CompositorState,
    pub xdg: XdgShellState,
    pub layer_shell: WlrLayerShellState,
    pub lock_manager: SessionLockManagerState,
    _capture_source: ImageCaptureSourceState,
    pub shm: ShmState,
    pub dmabuf: DmabufState,
    pub seats: SeatState<Knead>,
    pub data_device: DataDeviceState,
    pub primary: PrimarySelectionState,
    pub ext_control: ext_data_control::DataControlState,
    pub wlr_control: wlr_data_control::DataControlState,
    pub popups: PopupManager,
    _protocols: Protocols,
}

/// Kept only so their globals stay available.
struct Protocols {
    _outputs: OutputManagerState,
    _decoration: XdgDecorationState,
    _cursor_shape: CursorShapeManagerState,
    _fractional: FractionalScaleManagerState,
    _single_pixel: SinglePixelBufferState,
    _viewporter: ViewporterState,
}

#[derive(Default)]
pub struct Client {
    pub compositor: CompositorClientState,
    /// It should only see what every app may.
    pub sandboxed: bool,
}

impl ClientData for Client {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

pub fn tell_scale(surface: &WlSurface, states: &SurfaceData, scale: f64) {
    // For apps that only know whole numbers: too many, and never too few.
    send_surface_state(surface, states, scale.ceil() as i32, Transform::Normal);
    with_fractional_scale(states, |f| f.set_preferred_scale(scale));
}

impl Knead {
    fn open_window(handle: &LoopHandle<'static, Self>) -> Result<(Canvas, Output)> {
        let output = Output::new(
            "KNEAD-1".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Bread OS".into(),
                model: "Nested".into(),
                serial_number: "0".into(),
            },
        );
        output.change_current_state(None, Some(Transform::Flipped180), None, Some((0, 0).into()));
        let (window, events) = Nested::open(&output)?;
        handle
            .insert_source(events, |event, _, state| {
                let why = match event {
                    WinitEvent::Input(_) => Why::Input,
                    _ => Why::Window,
                };
                state.watch.woke(why);
                state.window_event(event);
            })
            .map_err(|e| anyhow!("{e}"))?;
        Ok((Canvas::Window(Box::new(window)), output))
    }

    fn open_unseen(plan: &Plan) -> Result<(Canvas, Output)> {
        let output = Output::new(
            format!("DESK-{}", plan.name),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Bread OS".into(),
                model: "Hidden".into(),
                serial_number: "0".into(),
            },
        );
        output.change_current_state(None, Some(Transform::Normal), None, Some((0, 0).into()));
        let unseen = Unseen::open(plan.node, plan.size, plan.scale)?;
        Ok((Canvas::Hidden(Box::new(unseen)), output))
    }

    pub fn new(
        events: &EventLoop<'static, Self>,
        display: Display<Self>,
        home: Home,
        login: bool,
    ) -> Result<Self> {
        let dh = display.handle();
        let handle = events.handle();

        let on_console = matches!(home, Home::Console);
        let (tty, mut gfx, output) = if let Home::Hidden(plan, _) = &home {
            let (gfx, output) = Self::open_unseen(plan)?;
            (None, gfx, output)
        } else if on_console {
            let settings = monitors::settings().unwrap_or_default();
            let (tty, gfx, output) = Tty::open(&handle, |found| {
                let placed = monitors::plans(&settings, found, false);
                placed.into_iter().map(|(plan, _)| plan).collect()
            })?;
            (Some(tty), gfx, output)
        } else {
            let (gfx, output) = Self::open_window(&handle)?;
            (None, gfx, output)
        };
        let primary = PrimarySelectionState::new::<Self>(&dh);
        // In a window, the desktop outside has the colours of the screen.
        let night = if on_console {
            Night::new(&dh)
        } else {
            Night::default()
        };
        let global = output.create_global::<Self>(&dh);
        crate::colour::register(&dh);

        let shm = ShmState::new::<Self>(&dh, gfx.shm_formats());
        let mut dmabuf = DmabufState::new();
        let (formats, device) = gfx.dmabuf_formats();
        match device.and_then(|d| DmabufFeedbackBuilder::new(d, formats.clone()).build().ok()) {
            Some(feedback) => {
                dmabuf.create_global_with_default_feedback::<Self>(&dh, &feedback);
            }
            None => {
                warn!("could not identify the GPU, so apps may use a slower path");
                dmabuf.create_global::<Self>(&dh, formats);
            }
        }

        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(Default::default(), 300, 30)
            .map_err(|e| anyhow!("no keyboard layout: {e}"))?;
        seat.add_pointer();

        let named = match &home {
            Home::Hidden(plan, _) => Some(plan.name.as_str()),
            _ => None,
        };
        let listener = match named {
            Some(name) => ListeningSocketSource::with_name(socket_name(name)),
            None => ListeningSocketSource::new_auto(),
        };
        let listener = listener.context("no free Wayland socket")?;
        let socket = listener.socket_name().to_os_string();
        let path = match named {
            Some(name) => control_socket(name)?,
            None => IpcServer::path_for(&socket)?,
        };
        let ipc = IpcServer::start(&handle, path)?;
        let hidden = match &home {
            Home::Hidden(plan, news) => Some(Hidden::new(&plan.name, news.clone())?),
            _ => None,
        };
        handle
            .insert_source(listener, |stream, _, state| {
                state.watch.woke(Why::Apps);
                if let Err(error) = state
                    .display
                    .insert_client(stream, Arc::new(Client::default()))
                {
                    warn!("an app could not connect: {error}");
                }
            })
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(
                Generic::new(display, Interest::READ, Trigger::Level),
                |_, display, state| {
                    state.watch.woke(Why::Apps);
                    // SAFETY: the display is never dropped or replaced here.
                    unsafe { display.get_mut().dispatch_clients(state)? };
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| anyhow!("{e}"))?;

        let mut state = Self {
            started: Instant::now(),
            signal: events.get_signal(),
            hidden,
            desks: Vec::new(),
            visit: None,
            world: World::new(Rect::new(0.0, 0.0, 1.0, 1.0), Look::default()),
            windows: HashMap::new(),
            rules: knead_core::rules::Rules::usual(),
            drawn: HashMap::new(),
            waiting: Vec::new(),
            names: None,
            places: Vec::new(),
            next_id: 1,
            binds: Vec::new(),
            scripts: Scripts::default(),
            layers: Layers::default(),
            lock: Lock::default(),
            wall: Wall::default(),
            x11: X11::default(),
            xwayland_shell: XWaylandShellState::new::<Self>(&dh),
            preview_of: None,
            at_bar: false,
            carrying: None,
            restoring: Vec::new(),
            memory: crate::session::Memory::default(),
            sharing: Sharing::new(&dh),
            monitor_overrides: Vec::new(),
            capture: Capture {
                outputs: OutputCaptureSourceState::new_with_filter::<Self, _>(&dh, trusted),
                copies: ImageCopyCaptureState::new_with_filter::<Self, _>(&dh, trusted),
                sessions: Vec::new(),
                frames: Vec::new(),
            },
            subscribers: Vec::new(),
            last_told: serde_json::Value::Null,
            gfx,
            tty,
            cursor: CursorImageStatus::default_named(),
            output,
            global,
            others: Vec::new(),
            active: None,
            refocus_later: false,
            repoint_later: false,
            place: Rect::new(0.0, 0.0, 1.0, 1.0),
            frames: Frames {
                layout_dirty: true,
                ..Frames::default()
            },
            lid_closed: false,
            away: Away::new(&dh, &handle),
            aim: Aim::new(&dh),
            asks: Asks::new(&dh),
            night,
            typing: Typing::new(&dh),
            seat,
            held: Held::default(),
            touch: crate::touch::Touch::default(),
            pen: crate::pen::Pen::default(),
            _pens: smithay::wayland::tablet_manager::TabletManagerState::new::<Self>(&dh),
            turning: crate::turn::Turning::default(),
            keys: crate::keys::Keys::default(),
            login: false,
            pointer_at: (0.0, 0.0).into(),
            stats: Stats::default(),
            watch: crate::slow::Watch::from_env(),
            apart: crate::apart::Apart::default(),
            timed_frames: 0,
            first_frame: true,
            battery_saver: false,
            compositor: CompositorState::new_v6::<Self>(&dh),
            xdg: XdgShellState::new::<Self>(&dh),
            layer_shell: WlrLayerShellState::new_with_filter::<Self, _>(&dh, trusted),
            lock_manager: SessionLockManagerState::new::<Self, _>(&dh, trusted),
            _capture_source: ImageCaptureSourceState::new(),
            shm,
            dmabuf,
            seats,
            data_device: DataDeviceState::new::<Self>(&dh),
            ext_control: ext_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary),
                trusted,
            ),
            wlr_control: wlr_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary),
                trusted,
            ),
            primary,
            popups: PopupManager::default(),
            _protocols: Protocols {
                _outputs: OutputManagerState::new_with_xdg_output::<Self>(&dh),
                _decoration: XdgDecorationState::new::<Self>(&dh),
                _cursor_shape: CursorShapeManagerState::new::<Self>(&dh),
                _fractional: FractionalScaleManagerState::new::<Self>(&dh),
                _single_pixel: SinglePixelBufferState::new::<Self>(&dh),
                _viewporter: ViewporterState::new::<Self>(&dh),
            },
            display: dh,
            handle,
            socket,
            ipc,
        };
        state.watch_battery_saver();
        state.apply_effects();
        state.resized();
        state.login = login;
        state.start_config();
        state.use_monitors();
        info!(
            wayland = %state.socket.display(),
            control = %state.ipc.path().display(),
            "ready"
        );
        Ok(state)
    }

    pub fn apply_effects(&mut self) {
        let look = &self.world.look;
        self.gfx.set_effects(Effects {
            rounding: look.rounding,
            shadow: look.shadow().map(|s| Shadow {
                range: s.range,
                power: s.power,
                colour: look.theme.shadow_colour,
            }),
            blur: look.blur().filter(|_| !self.battery_saver).map(|b| Blur {
                size: b.size,
                passes: b.passes,
            }),
            clear: look.panel,
            font: look.theme.font.clone(),
            curve: look.theme.curve,
            pointer: (look.pointer_theme.clone(), look.theme.pointer_size as u32),
        });
        self.on_each(Self::queue_redraw);
    }

    /// Blur goes off while the laptop is in its low power profile. The kernel
    /// says when that changes, so nothing has to keep checking.
    fn watch_battery_saver(&mut self) {
        let path = std::env::var_os("KNEAD_POWER_PROFILE").map_or_else(
            || PathBuf::from("/sys/firmware/acpi/platform_profile"),
            PathBuf::from,
        );
        let Ok(file) = File::open(&path) else {
            return;
        };
        self.battery_saver = is_low_power(&file);
        // Edge, because a file like this always counts as readable.
        let source = Generic::new(file, Interest::READ, Trigger::Edge);
        let watching = self.handle.insert_source(source, |_, file, state| {
            state.watch.woke(Why::Files);
            let saver = is_low_power(file);
            if state.battery_saver != saver {
                state.battery_saver = saver;
                state.apply_effects();
            }
            Ok(PostAction::Continue)
        });
        if let Err(error) = watching {
            tracing::debug!("{} will not be watched: {error}", path.display());
        }
    }

    pub fn after_events(&mut self) {
        self.stats.wakeups += 1;
        self.watch.turn();
        self.check_locker();
        self.remember_soon();
        self.share_windows();
        self.tell_scripts();
        if let Err(error) = self.display.flush_clients() {
            warn!("could not reach an app: {error}");
        }
    }

    fn window_event(&mut self, event: WinitEvent) {
        match event {
            WinitEvent::Resized { .. } => self.resized(),
            WinitEvent::Input(event) => self.input(event),
            WinitEvent::Redraw => self.redraw(),
            WinitEvent::CloseRequested => self.signal.stop(),
            WinitEvent::Focus(false) => {
                self.stop_repeat();
                self.end_hint();
            }
            WinitEvent::Focus(true) => {}
        }
    }

    pub fn screen_size(&self) -> smithay::utils::Size<f64, Logical> {
        self.output
            .current_mode()
            .map_or((1, 1).into(), |m| m.size)
            .to_f64()
            .to_logical(self.scale())
    }

    pub fn scale(&self) -> f64 {
        self.output.current_scale().fractional_scale()
    }

    pub fn resized(&mut self) {
        let main = self.output.name();
        let mode = self.gfx.mode(&main);
        self.output.change_current_state(
            Some(mode),
            None,
            Some(Scale::Fractional(self.gfx.scale(&main))),
            Some(self.corner().to_i32_round()),
        );
        self.output.set_preferred(mode);
        self.scale_x11();
        self.tell_scale();
        let size = self.screen_size();
        self.world.set_screen(Rect::new(0.0, 0.0, size.w, size.h));
        (self.place.w, self.place.h) = (size.w, size.h);
        self.arrange_layers();
        self.resize_lock();
        self.refit_wallpaper();
    }

    /// Tell a surface how many pixels to draw, so that none are stretched.
    pub fn suggest_scale(&self, surface: &WlSurface, states: &SurfaceData) {
        tell_scale(surface, states, self.scale());
    }

    /// Tell apps which screen they are on, and its scale.
    pub fn tell_scale(&self) {
        let tell = |surface: &WlSurface, states: &SurfaceData| self.suggest_scale(surface, states);
        for (id, window) in &self.windows {
            if self.world.contains(*id) {
                window.with_surfaces(|surface, states| {
                    self.output.enter(surface);
                    tell(surface, states);
                });
            } else {
                window.with_surfaces(|surface, _| self.output.leave(surface));
            }
        }
        if self.is_active() {
            for window in &self.waiting {
                window.with_surfaces(tell);
            }
        }
        for layer in layer_map_for_output(&self.output).layers() {
            layer.with_surfaces(tell);
        }
        if let Some(surface) = self.lock_surface() {
            with_surfaces_surface_tree(&surface, tell);
        }
    }

    // Windows

    pub fn id_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, w)| w.wl_surface().as_deref() == Some(surface))
            .map(|(id, _)| *id)
    }

    pub fn toplevel(&self, id: WindowId) -> Option<&ToplevelSurface> {
        self.windows.get(&id)?.toplevel()
    }

    pub fn show_window(&mut self, window: Window, float: Option<(f64, f64)>) {
        let id = WindowId(self.next_id);
        self.next_id += 1;
        let ruling = self.ruling(&window);
        let how = Opening {
            quiet: ruling.focus == Some(false),
            pinned: ruling.pin == Some(true) || ruling.side.is_some(),
            at: ruling.position,
            beside: ruling.beside(),
        };
        window.with_surfaces(|surface, _| self.output.enter(surface));
        self.windows.insert(id, window);
        let from = self.held.pressed_at.map_or_else(
            || knead_core::Point {
                x: self.screen_size().w / 2.0,
                y: 20.0,
            },
            |p| knead_core::Point { x: p.x, y: p.y },
        );
        // Those that closed have faded out by now.
        self.drawn.retain(|id, _| self.windows.contains_key(id));
        self.world.open_as(id, float, Some(from), how);
        self.redress(id);
        if !self.place_in_scene(id) {
            self.send_by_rule(id);
        }
        if let Some(pid) = self.process_of(id) {
            let (app, _) = self.names(id);
            self.set_apart(app.unwrap_or_default(), pid);
        }
        self.changed();
        self.refocus();
    }

    pub fn hide_window(&mut self, id: WindowId) -> Option<Window> {
        let screen = self.screen_of(id);
        let window = self.windows.remove(&id)?;
        self.on(&screen?, |state| {
            state.world.close(id);
            state.changed();
            state.refocus();
        });
        Some(window)
    }

    /// The size an app should draw at, inside its border.
    pub fn content_size(rect: Rect, border: f64) -> (i32, i32) {
        let r = rect.inset(border);
        (r.w.round() as i32, r.h.round() as i32)
    }

    /// Something about the layout changed: tell apps at the next frame.
    pub fn changed(&mut self) {
        self.frames.layout_dirty = true;
        self.scripts.dirty = true;
        self.memory.dirty = true;
        self.queue_redraw();
    }

    fn configure_windows(&mut self) {
        let focused = self.world.focused().filter(|_| self.is_active());
        for (id, window) in &self.windows {
            let Some(rect) = self.world.app_size(*id) else {
                continue;
            };
            if let Some(x11) = window.x11_surface() {
                self.configure_x11(*id, x11, rect);
                continue;
            }
            let Some(toplevel) = window.toplevel() else {
                continue;
            };
            let fullscreen = self.world.is_fullscreen(*id);
            let border = if fullscreen { 0.0 } else { self.border_of(*id) };
            let size = Self::content_size(rect, border);
            let floating = self.world.is_floating(*id);
            toplevel.with_pending_state(|state| {
                state.size = Some(size.into());
                set(state, xdg_toplevel::State::Activated, focused == Some(*id));
                set(state, xdg_toplevel::State::Fullscreen, fullscreen);
                set_tiled(state, !floating && !fullscreen);
            });
            toplevel.send_pending_configure();
        }
    }

    /// Give the keyboard to the window the layout says is focused.
    pub fn refocus(&mut self) {
        if self.active.is_some() {
            self.refocus_later = true;
            return;
        }
        let window = self.world.focused().and_then(|id| self.windows.get(&id));
        let x11 = window.and_then(|w| w.x11_surface().cloned());
        let surface = if self.locked() {
            self.lock_surface().map(Focus::from)
        } else if self.visit.is_some() {
            None
        } else if let Some(layer) = self.layer_focus() {
            Some(layer.into())
        } else if let Some(x11) = &x11 {
            Some(Focus::X11(Box::new(x11.clone())))
        } else {
            window
                .and_then(|w| w.wl_surface())
                .map(|s| s.into_owned().into())
        };
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() != surface {
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            if let Some(x11) = x11 {
                self.raise_x11(&x11);
            }
        }
        self.keys_refocus();
    }

    pub fn lay_out(&mut self, action: &Action) -> Result<(), String> {
        self.mind_the_others();
        self.world.apply(action)?;
        self.changed();
        self.refocus();
        Ok(())
    }

    pub fn act(&mut self, action: &Action) -> Result<(), String> {
        if let Action::Focus {
            workspace: Some(to),
            direction: None,
        }
        | Action::Move { workspace: to } = action
            && let Some(name) = self.place_numbered(to)
        {
            return self.go_to_named(&name, matches!(action, Action::Move { .. }));
        }
        match action {
            Action::Lock if self.hidden.is_some() => {
                return Err("only the user's own desktop can be locked".into());
            }
            Action::Keyboard => self.toggle_keys(),
            // What BOS's binds and apps use to lock.
            Action::Exec { command }
                if command.trim() == "loginctl lock-session" && self.hidden.is_none() =>
            {
                self.start_locker();
            }
            Action::Exec { command } => {
                // The panel does what these apps do, when there is one.
                if let Some(open) = in_panel(command)
                    && !self.subscribers.is_empty()
                {
                    let open = open.into();
                    return self.act(&Action::Panel { open });
                }
                if let Some(word) = session_wide(command, self.tty.is_some()) {
                    return Err(format!(
                        "{word} would act on the desktop outside this window"
                    ));
                }
                self.spawn(&["sh".into(), "-c".into(), command.clone()]);
            }
            Action::Exit => self.signal.stop(),
            Action::Lock => self.start_locker(),
            Action::Call(id) => self.call_script(*id),
            Action::Scene { open } => {
                if self.subscribers.is_empty() {
                    return Err("nothing is keeping scenes".into());
                }
                self.broadcast("scene", &serde_json::json!({ "open": open }));
            }
            Action::Panel { open } => {
                if self.subscribers.is_empty() {
                    return Err("nothing is showing the panel".into());
                }
                self.broadcast("panel", &serde_json::json!({ "open": open }));
            }
            Action::Close => {
                let id = self.world.focused().ok_or("no window is focused")?;
                if let Some(toplevel) = self.toplevel(id) {
                    toplevel.send_close();
                } else if let Some(x11) = self.windows.get(&id).and_then(Window::x11_surface) {
                    x11.close().map_err(|e| e.to_string())?;
                }
            }
            Action::Show { window } => {
                let screen = self.screen_of(*window).ok_or("no such window")?;
                if screen != self.output.name() {
                    self.jump_to(&screen);
                }
                self.lay_out(action)?;
            }
            Action::NameWorkspace { name } => self.name_workspace(name)?,
            Action::Focus {
                direction: None,
                workspace: Some(WorkspaceRef::Named(name)),
            } => self.go_to_named(name, false)?,
            Action::Move {
                workspace: WorkspaceRef::Named(name),
            } => self.go_to_named(name, true)?,
            Action::Focus {
                direction: Some(to),
                workspace: None,
            } => {
                // Past the last window is the next screen.
                if let Err(why) = self.lay_out(action) {
                    let screen = self.screen_beside(*to).ok_or(why)?;
                    self.jump_to(&screen);
                }
            }
            Action::MoveDir { direction } => {
                if let Err(why) = self.lay_out(action) {
                    let screen = self.screen_beside(*direction).ok_or(why.clone())?;
                    let id = self.world.focused().ok_or(why.clone())?;
                    let luggage = self.world.send_away(id).ok_or(why)?;
                    self.jump_to(&screen);
                    self.world.receive(luggage);
                    self.windows_moved();
                }
            }
            other => self.lay_out(other)?,
        }
        Ok(())
    }

    /// Keep the bar and panel running. It leaves by itself when we do.
    pub fn start_shell(&self) {
        let program = std::env::var_os("KNEAD_SHELL").map_or_else(
            || {
                let beside = std::env::current_exe().ok()?.with_file_name("bread-shell");
                beside.exists().then_some(beside)
            },
            |path| Some(PathBuf::from(path)).filter(|p| !p.as_os_str().is_empty()),
        );
        let Some(program) = program else {
            info!("bread-shell was not found, so there is no bar");
            return;
        };
        let mut command = Command::new(&program);
        crate::keeper::without_ours(&mut command)
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("KNEAD_SOCKET", self.ipc.path())
            .env("XDG_CURRENT_DESKTOP", "Knead")
            .env("XDG_SESSION_TYPE", "wayland")
            .env("DISPLAY", self.x11_display())
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .stdin(Stdio::null());
        std::thread::spawn(move || {
            let mut quick = 0;
            while quick < 5 {
                let begun = Instant::now();
                match command.status() {
                    Ok(status) => warn!("bread-shell stopped: {status}"),
                    Err(error) => {
                        warn!("{}: {error}", program.display());
                        return;
                    }
                }
                quick = if begun.elapsed() < Duration::from_secs(10) {
                    quick + 1
                } else {
                    0
                };
                std::thread::sleep(Duration::from_millis(100 << quick));
            }
            warn!("bread-shell keeps stopping, so it will not be started again");
        });
    }

    /// Say that `--quit-after` is about to end everything.
    pub fn warn_before_end(&self, limit: Duration) {
        let notice = if limit > Duration::from_secs(60) {
            30
        } else {
            10
        };
        let Some(wait) = limit.checked_sub(Duration::from_secs(notice)) else {
            return;
        };
        self.timer(wait, move |state| {
            // Through our own bar: another desktop may own notifications.
            let said = serde_json::json!({
                "title": format!("Knead quits in {notice} seconds"),
                "body": "Save your work. Every app in it will close.",
            });
            state.broadcast("say", &said);
            TimeoutAction::Drop
        });
    }

    /// Where X11 apps should connect, or nowhere.
    pub fn x11_display(&self) -> String {
        let display = self.x11.display;
        display.map_or(String::new(), |n| format!(":{n}"))
    }

    /// For apps that draw the pointer themselves.
    fn pointer_for_apps(&self) -> Vec<(&'static str, String)> {
        let look = &self.world.look;
        let size = look.theme.pointer_size as u32;
        let theme =
            (!look.pointer_theme.is_empty()).then(|| ("XCURSOR_THEME", look.pointer_theme.clone()));
        let size = (size > 0).then(|| ("XCURSOR_SIZE", size.to_string()));
        theme.into_iter().chain(size).collect()
    }

    /// The program that asks who it is. It speaks to greetd itself.
    pub fn start_login(&self, command: &[String]) -> Result<std::process::Child> {
        let mut program = Command::new(&command[0]);
        program
            .args(&command[1..])
            .envs(self.pointer_for_apps())
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("XDG_SESSION_TYPE", "wayland")
            .env_remove("DISPLAY")
            .stdin(Stdio::null());
        program
            .spawn()
            .with_context(|| format!("could not start {}", command[0]))
    }

    pub fn spawn(&self, command: &[String]) {
        self.spawn_with(command, &[]);
    }

    /// Start a program, telling it something that is only for it.
    pub fn spawn_with(&self, command: &[String], envs: &[(&str, &str)]) {
        if self.login {
            warn!("not started before logging in: {command:?}");
            return;
        }

        // The outer shell exits at once, so nothing is left for us to reap.
        let result = crate::keeper::without_ours(&mut Command::new("sh"))
            .args(["-c", "\"$@\" &", "sh"])
            .args(command)
            .envs(self.pointer_for_apps())
            .envs(self.env_for_apps())
            .envs(envs.iter().copied())
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .stdin(Stdio::null())
            .status();
        if let Err(error) = result {
            warn!("could not start {command:?}: {error}");
        }
    }

    /// What is under a point.
    pub fn under(&self, at: Point<f64, Logical>) -> Option<Hit> {
        if self.on_keys(at) {
            return None;
        }
        if self.locked() {
            let surface = self.lock_surface()?;
            let found = under_from_surface_tree(&surface, at, (0, 0), WindowSurfaceType::ALL);
            return found.map(|(s, p)| Hit::Layer(s, p.to_f64()));
        }
        if self.is_away() {
            return None;
        }
        if let Some(hit) = self.layer_under(at, &[Layer::Overlay, Layer::Top]) {
            return Some(hit);
        }
        if let Some(hit) = self.loose_x11_under(at) {
            return Some(hit);
        }
        let point = knead_core::Point { x: at.x, y: at.y };
        for placed in self.world.visible() {
            let tabs = self.world.tabs(placed.id);
            if let Some((id, _)) = tabs
                .iter()
                .flat_map(|t| &t.tabs)
                .find(|(_, r)| r.contains(point))
            {
                return Some(Hit::Tab(*id));
            }
            let Some(window) = self.windows.get(&placed.id) else {
                continue;
            };
            if placed.picture {
                if placed.rect.contains(point) {
                    return Some(Hit::Picture(placed.id));
                }
                continue;
            }
            let border = if placed.fullscreen {
                0.0
            } else {
                self.border_of(placed.id)
            };
            let content = placed.rect.inset(border);
            let origin = Point::from((content.x, content.y)) - window.geometry().loc.to_f64();
            let find = |kind| {
                window
                    .surface_under(at - origin, kind)
                    .map(|(s, p)| (s, p.to_f64() + origin))
            };
            if let Some(popup) = find(WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE) {
                return Some(Hit::Window(placed.id, Some(popup)));
            }
            if placed.rect.contains(point) {
                let kind = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
                let inside = content.contains(point).then(|| find(kind)).flatten();
                return Some(Hit::Window(placed.id, inside));
            }
        }
        if self.world.zoomed() {
            return self.world.workspace_at(point).map(Hit::Workspace);
        }
        self.layer_under(at, &[Layer::Bottom, Layer::Background])
    }

    // Frames

    /// Ask for a frame. Nothing is drawn, and nothing wakes, without this.
    pub fn queue_redraw(&mut self) {
        if !self.frames.queued {
            self.frames.queued = true;
            match &mut self.gfx {
                Canvas::Window(window) => window.request_redraw(),
                // If it is not ready, its next answer brings the redraw.
                Canvas::Screen(screen) if screen.ready(&self.output.name()) => {
                    let main = self.output.name();
                    self.handle.insert_idle(move |state| {
                        state.on(&main, |state| {
                            if state.frames.queued {
                                state.redraw();
                            }
                        });
                    });
                }
                Canvas::Screen(_) => {}
                Canvas::Hidden(_) => {
                    self.handle.insert_idle(|state| {
                        if state.frames.queued {
                            state.redraw();
                        }
                    });
                }
            }
        }
    }

    pub fn redraw(&mut self) {
        let main = self.output.name();
        if self.gfx.screen().is_some_and(|s| !s.ready(&main)) {
            self.frames.queued = true;
            return;
        }
        let begun = Instant::now();
        let mut laps = Laps::start(self.watch.timing(), begun);
        self.frames.queued = false;
        // After a rest, start with one ordinary frame instead of a big jump.
        let dt = self.frames.last.map_or(FRAME, |t| {
            begun.duration_since(t).min(Duration::from_millis(50))
        });
        self.aim_bars();
        let was_moving = self.world.animating() || self.layers.animating();
        let fading = self.wall.animating();
        let spring = self.world.look.spring;
        if let Some(hidden) = &mut self.hidden {
            hidden.turn += 1;
            self.settle();
        }
        let moving = self.world.step(dt.as_secs_f64()) | self.layers.step(spring, dt.as_secs_f64());
        if self.wall.step(spring, dt.as_secs_f64()) {
            self.gfx.drop_old_wallpaper(&main);
        }
        let covering = self.lock.animating();
        // Every screen shows the same moment of it.
        if covering && self.is_active() {
            self.lock.step(spring, dt.as_secs_f64());
            if !self.lock.animating() {
                self.on_each(Self::queue_redraw);
            }
        }
        let typing = self.keys_moving();
        self.step_keys(dt.as_secs_f64());
        let moving = moving || fading || covering || typing;
        self.frames.last = moving.then_some(begun);
        let relaid = std::mem::take(&mut self.frames.layout_dirty);
        if relaid {
            self.configure_windows();
        }
        laps.lap("arrange");

        let covering = self.lock.animating();
        let items = if covering {
            self.half_locked_scene()
        } else if self.locked() {
            self.lock_scene()
        } else if let Some(there) = self.visit_scene() {
            there
        } else {
            self.scene()
        };
        let mut items = items;
        let away = self.is_away() && !covering;
        if !away {
            items.splice(0..0, self.draw_keys());
        }
        if self.is_active() && !away {
            items.splice(0..0, self.pointer_item());
        }
        let full = self.world.visible().iter().any(|p| p.fullscreen);
        if let Some(screen) = self.gfx.screen() {
            screen.set_full(&main, full && !self.lock.animating());
        }
        laps.lap("scene");
        let mut picture = None;
        let wanted = self.capture.frames.iter().any(|(on, _)| *on == main);
        let scale = self.scale();
        let draw_scope = self
            .watch
            .timing()
            .then(knead_render::timing::DrawScope::start);
        let (drawn, draw_worked) =
            match self
                .gfx
                .draw(&main, &items, scale, wanted.then_some(&mut picture))
            {
                Ok(drawn) => (drawn, true),
                Err(error) => {
                    warn!("{error:#}");
                    if self.gfx.draws_pointer() {
                        let main = main.clone();
                        self.timer(Duration::from_millis(200), move |state| {
                            state.on(&main, Self::queue_redraw);
                            TimeoutAction::Drop
                        });
                    }
                    (false, false)
                }
            };
        let draw_timing = draw_scope.map(|scope| scope.finish());
        laps.lap("draw");
        if wanted {
            self.deliver_captures(picture.as_deref());
        }
        if draw_worked {
            // Nobody keeps track of what changed where nothing is shown.
            self.share_screen(&items, drawn || self.hidden.is_some());
            self.show_frame(&items);
        }
        laps.lap("share");
        // Not while a screen may still be showing the desktop.
        let behind = self.gfx.screen().is_some_and(|s| s.behind(&main));
        self.frames.covered = self.locked() && !covering && draw_worked && !behind;
        if self.frames.covered && self.others.iter().all(|m| m.frames.covered) {
            self.lock_shown();
        }
        self.popups.cleanup();
        if draw_worked {
            self.frame_made(drawn);
        }
        if was_moving || relaid {
            self.repoint();
        }
        let first = drawn && self.first_frame;
        if drawn {
            if first {
                self.first_frame = false;
            } else {
                self.stats.frames += 1;
            }
            self.release_apps();
            if moving {
                self.queue_redraw();
            }
        } else {
            self.start_frame_timer();
        }
        laps.lap("answer");
        let took = if first {
            self.watch.discard(laps)
        } else {
            self.watch.finish(laps, self.uptime(), draw_timing)
        };
        if first {
            info!("first frame took {:.1} ms", took.as_secs_f64() * 1000.0);
        } else {
            self.time_frame(took);
        }
    }

    /// Nobody watches a hidden desktop, so nothing there moves slowly.
    pub fn settle(&mut self) {
        let spring = self.world.look.spring;
        for _ in 0..200 {
            if !(self.world.step(0.05) | self.layers.step(spring, 0.05)) {
                break;
            }
        }
    }

    pub fn control_path(&self) -> &std::path::Path {
        self.ipc.path()
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    /// Let go of any menu or drag an app is holding on to.
    pub fn drop_grabs(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(self, serial, smithay::backend::input::InputTime::now());
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
        }
    }

    /// Tell the apps on screen they can draw again. Hidden ones are left to
    /// sleep.
    fn release_apps(&mut self) {
        let time = self.started.elapsed();
        if self.locked() {
            if let Some(surface) = self.lock_surface() {
                let output = self.output.clone();
                send_frames_surface_tree(&surface, &self.output, time, None, |_, _| {
                    Some(output.clone())
                });
            }
            return;
        }
        for placed in self.world.visible() {
            if let Some(window) = self.windows.get(&placed.id) {
                window.send_frame(&self.output, time, None, |_, _| Some(self.output.clone()));
            }
        }
        self.release_loose_x11(time);
        for placed in self.previewed() {
            if let Some(window) = self.windows.get(&placed.id) {
                window.send_frame(&self.output, time, None, |_, _| Some(self.output.clone()));
            }
        }
        self.release_layers(time);
    }

    fn start_frame_timer(&mut self) {
        if self.frames.timer {
            return;
        }
        let main = self.output.name();
        let timer = self
            .handle
            .insert_source(Timer::from_duration(FRAME), move |_, _, state| {
                state.watch.woke(Why::Timer);
                state.on(&main, |state| {
                    state.frames.timer = false;
                    state.release_apps();
                    if state.world.animating()
                        || state.layers.animating()
                        || state.wall.animating()
                        || state.keys_moving()
                        || state.lock.animating()
                    {
                        state.queue_redraw();
                    }
                });
                TimeoutAction::Drop
            });
        self.frames.timer = timer.is_ok();
    }

    pub fn timer(
        &self,
        first: Duration,
        mut each: impl FnMut(&mut Self) -> TimeoutAction + 'static,
    ) -> Option<RegistrationToken> {
        self.handle
            .insert_source(Timer::from_duration(first), move |_, _, state| {
                state.watch.woke(Why::Timer);
                each(state)
            })
            .ok()
    }

    fn time_frame(&mut self, took: Duration) {
        let ms = took.as_secs_f64() * 1000.0;
        let n = f64::from(self.timed_frames);
        self.stats.cpu_ms_average = (self.stats.cpu_ms_average * n + ms) / (n + 1.0);
        self.stats.cpu_ms_worst = self.stats.cpu_ms_worst.max(ms);
        self.timed_frames += 1;
    }

    /// Current counters. Frame times start again from here.
    pub fn take_stats(&mut self) -> Stats {
        let mut stats = self.stats.clone();
        stats.blurs = self.gfx.blurs();
        if let Some((average, worst)) = self.gfx.take_gpu_times() {
            stats.gpu_ms_average = Some(average);
            stats.gpu_ms_worst = Some(worst);
        }
        self.watch.flush_draw_logs();
        stats.slow = self.watch.slow();
        self.stats.cpu_ms_average = 0.0;
        self.stats.cpu_ms_worst = 0.0;
        self.timed_frames = 0;
        stats
    }
}

/// Reads from the start each time, which also re-arms the kernel's notice.
fn is_low_power(file: &File) -> bool {
    let mut text = [0; 32];
    file.read_at(&mut text, 0)
        .is_ok_and(|n| text[..n].trim_ascii() == b"low-power")
}

pub fn set(
    state: &mut smithay::wayland::shell::xdg::ToplevelState,
    which: xdg_toplevel::State,
    on: bool,
) {
    if on {
        state.states.set(which);
    } else {
        state.states.unset(which);
    }
}

pub fn set_tiled(state: &mut smithay::wayland::shell::xdg::ToplevelState, on: bool) {
    use xdg_toplevel::State;
    for edge in [
        State::TiledLeft,
        State::TiledRight,
        State::TiledTop,
        State::TiledBottom,
    ] {
        set(state, edge, on);
    }
}

/// The part of the panel that takes the place of an app.
fn in_panel(command: &str) -> Option<&'static str> {
    let mut words = command.split_whitespace();
    if words.next() == Some("breadshot") {
        return match words.next()? {
            "region" if words.any(|w| w == "-c" || w == "--clipboard-only") => Some("shot:copy"),
            "region" | "window" => Some("shot:region"),
            "active-window" => Some("shot:window"),
            "output" | "active-output" => Some("shot:screen"),
            _ => None,
        };
    }
    // It asks Hyprland where windows are, so it cannot work here.
    if command.split_whitespace().next() == Some("hyprshot") {
        let has = |word: &str| command.split_whitespace().any(|w| w == word);
        return Some(if has("output") {
            "shot:screen"
        } else if has("--clipboard-only") {
            "shot:copy"
        } else {
            "shot:region"
        });
    }
    match command.trim().trim_start_matches("bash -c ") {
        "breadbox" => Some("find"),
        "breadclip" => Some("clip"),
        "breadpad" => Some("pad"),
        "breadman" => Some("notes"),
        "breadpaper library" | "breadpaper browse" => Some("paper"),
        _ => None,
    }
}

/// Commands that reach past a nested window and act on the real login.
/// On a console of its own only `hyprctl` does, if Hyprland is on another.
fn session_wide(command: &str, on_console: bool) -> Option<&str> {
    let refused: &[&str] = if on_console {
        &["hyprctl"]
    } else {
        &["loginctl", "systemctl", "hyprctl", "breadlock"]
    };
    command
        .split(|c: char| c.is_whitespace() || ";&|()'\"".contains(c))
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .find(|word| refused.contains(word))
}

#[cfg(test)]
mod tests {
    use super::{in_panel, session_wide};

    #[test]
    fn hyprland_only_screenshots_use_our_own_tool() {
        let shot = |c| in_panel(&format!("hyprshot {c} -o ~/Pictures"));
        assert_eq!(shot("-m output"), Some("shot:screen"));
        assert_eq!(shot("-m region"), Some("shot:region"));
        let copy = shot("-m window -m region --clipboard-only");
        assert_eq!(copy, Some("shot:copy"));
    }

    #[test]
    fn nested_sessions_cannot_lock_the_real_one() {
        assert_eq!(
            session_wide("loginctl lock-session", false),
            Some("loginctl")
        );
        assert_eq!(
            session_wide("sh -c 'sleep 1; /usr/bin/systemctl suspend'", false),
            Some("systemctl")
        );
        assert_eq!(session_wide("kitty --title systemctl-notes", false), None);
        assert_eq!(session_wide("systemctl suspend", true), None);
        assert_eq!(session_wide("hyprctl reload", true), Some("hyprctl"));
    }
}
