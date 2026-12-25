use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use knead_core::{
    Action, Rect, WindowId, World,
    config::{self, Bind, Look},
};
use knead_ipc::Stats;
use knead_render::{Border, Item, Nested};
use smithay::{
    backend::winit::WinitEvent,
    desktop::{PopupManager, Window, WindowSurfaceType},
    input::{Seat, SeatState},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, LoopSignal, Mode as Trigger, PostAction,
            RegistrationToken,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Transform},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufFeedbackBuilder, DmabufState},
        fractional_scale::FractionalScaleManagerState,
        output::OutputManagerState,
        selection::{data_device::DataDeviceState, primary_selection::PrimarySelectionState},
        shell::xdg::{ToplevelSurface, XdgShellState, decoration::XdgDecorationState},
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
    },
};
use tracing::{info, warn};

use crate::{input::Held, ipc::IpcServer};

/// How long to wait before telling apps to carry on when there was nothing
/// new to draw, and so no refresh to pace them.
const FRAME: Duration = Duration::from_micros(16_667);

pub struct Knead {
    pub display: DisplayHandle,
    pub handle: LoopHandle<'static, Knead>,
    pub signal: LoopSignal,
    started: Instant,
    socket: OsString,
    ipc: IpcServer,

    pub world: World,
    pub windows: HashMap<WindowId, Window>,
    /// Windows that exist but have not shown anything yet.
    pub waiting: Vec<Window>,
    next_id: u64,
    pub binds: Vec<Bind>,

    pub gfx: Nested,
    pub output: Output,
    redraw_queued: bool,
    frame_timer: bool,
    layout_dirty: bool,
    last_frame: Option<Instant>,

    pub seat: Seat<Knead>,
    pub held: Held,
    pub pointer_at: Point<f64, Logical>,
    pub stats: Stats,
    timed_frames: u32,

    pub compositor: CompositorState,
    pub xdg: XdgShellState,
    pub shm: ShmState,
    pub dmabuf: DmabufState,
    pub seats: SeatState<Knead>,
    pub data_device: DataDeviceState,
    pub primary: PrimarySelectionState,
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
}

impl ClientData for Client {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

impl Knead {
    pub fn new(events: &EventLoop<'static, Self>, display: Display<Self>) -> Result<Self> {
        let dh = display.handle();
        let handle = events.handle();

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
        let (mut gfx, winit) = Nested::open(&output)?;
        output.create_global::<Self>(&dh);
        output.change_current_state(None, Some(Transform::Flipped180), None, Some((0, 0).into()));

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

        let listener = ListeningSocketSource::new_auto().context("no free Wayland socket")?;
        let socket = listener.socket_name().to_os_string();
        let ipc = IpcServer::start(&handle, &socket)?;
        handle
            .insert_source(listener, |stream, _, state| {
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
                    // SAFETY: the display is never dropped or replaced here.
                    unsafe { display.get_mut().dispatch_clients(state)? };
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| anyhow!("{e}"))?;
        handle
            .insert_source(winit, |event, _, state| state.window_event(event))
            .map_err(|e| anyhow!("{e}"))?;

        let (binds, look) = load_config();
        let mut state = Self {
            started: Instant::now(),
            signal: events.get_signal(),
            world: World::new(Rect::new(0.0, 0.0, 1.0, 1.0), look),
            windows: HashMap::new(),
            waiting: Vec::new(),
            next_id: 1,
            binds,
            gfx,
            output,
            redraw_queued: false,
            frame_timer: false,
            layout_dirty: true,
            last_frame: None,
            seat,
            held: Held::default(),
            pointer_at: (0.0, 0.0).into(),
            stats: Stats::default(),
            timed_frames: 0,
            compositor: CompositorState::new::<Self>(&dh),
            xdg: XdgShellState::new::<Self>(&dh),
            shm,
            dmabuf,
            seats,
            data_device: DataDeviceState::new::<Self>(&dh),
            primary: PrimarySelectionState::new::<Self>(&dh),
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
        state.resized();
        info!(
            wayland = %state.socket.display(),
            control = %state.ipc.path().display(),
            "ready"
        );
        Ok(state)
    }

    pub fn after_events(&mut self) {
        self.stats.wakeups += 1;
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
            WinitEvent::Focus(false) => self.stop_repeat(),
            WinitEvent::Focus(true) => {}
        }
    }

    pub fn scale(&self) -> f64 {
        self.output.current_scale().fractional_scale()
    }

    fn resized(&mut self) {
        let mode = Mode {
            size: self.gfx.size(),
            refresh: 60_000,
        };
        self.output.change_current_state(
            Some(mode),
            None,
            Some(Scale::Fractional(self.gfx.scale())),
            None,
        );
        self.output.set_preferred(mode);
        let size = mode.size.to_f64().to_logical(self.scale());
        self.world.set_screen(Rect::new(0.0, 0.0, size.w, size.h));
        self.changed();
    }

    // Windows

    pub fn id_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, w)| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .map(|(id, _)| *id)
    }

    pub fn toplevel(&self, id: WindowId) -> Option<&ToplevelSurface> {
        self.windows.get(&id)?.toplevel()
    }

    pub fn show_window(&mut self, window: Window, float: Option<(f64, f64)>) {
        let id = WindowId(self.next_id);
        self.next_id += 1;
        window.with_surfaces(|surface, _| self.output.enter(surface));
        self.windows.insert(id, window);
        self.world.open(id, float);
        self.changed();
        self.refocus();
    }

    pub fn hide_window(&mut self, id: WindowId) -> Option<Window> {
        let window = self.windows.remove(&id)?;
        self.world.close(id);
        self.changed();
        self.refocus();
        Some(window)
    }

    fn border(&self) -> f64 {
        self.world.look.border
    }

    /// The size an app should draw at, inside its border.
    pub fn content_size(&self, rect: Rect, bare: bool) -> (i32, i32) {
        let r = if bare {
            rect
        } else {
            rect.inset(self.border())
        };
        (r.w.round() as i32, r.h.round() as i32)
    }

    /// Something about the layout changed: tell apps at the next frame.
    pub fn changed(&mut self) {
        self.layout_dirty = true;
        self.queue_redraw();
    }

    fn configure_windows(&mut self) {
        let focused = self.world.focused();
        for (id, window) in &self.windows {
            let (Some(toplevel), Some(rect)) = (window.toplevel(), self.world.target(*id)) else {
                continue;
            };
            let fullscreen = self.world.is_fullscreen(*id);
            let size = self.content_size(rect, fullscreen);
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
        let surface = self
            .world
            .focused()
            .and_then(|id| self.toplevel(id))
            .map(|t| t.wl_surface().clone());
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() != surface {
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn act(&mut self, action: &Action) -> Result<(), String> {
        match action {
            Action::Exec { command } => {
                if let Some(word) = session_wide(command) {
                    return Err(format!(
                        "{word} would act on the desktop outside this window"
                    ));
                }
                self.spawn(&["sh".into(), "-c".into(), command.clone()]);
            }
            Action::Exit => self.signal.stop(),
            Action::Close => {
                let id = self.world.focused().ok_or("no window is focused")?;
                if let Some(toplevel) = self.toplevel(id) {
                    toplevel.send_close();
                }
            }
            other => {
                self.world.apply(other)?;
                self.changed();
                self.refocus();
            }
        }
        Ok(())
    }

    pub fn spawn(&self, command: &[String]) {
        // The outer shell exits at once, so nothing is left for us to reap.
        let result = Command::new("sh")
            .args(["-c", "\"$@\" &", "sh"])
            .args(command)
            .env("WAYLAND_DISPLAY", &self.socket)
            .env("KNEAD_SOCKET", self.ipc.path())
            .env("XDG_CURRENT_DESKTOP", "Knead")
            .env_remove("DISPLAY")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .stdin(Stdio::null())
            .status();
        if let Err(error) = result {
            warn!("could not start {command:?}: {error}");
        }
    }

    /// What is under a point: the window, and the surface inside it with the
    /// position of its corner.
    #[allow(clippy::type_complexity)]
    pub fn under(
        &self,
        at: Point<f64, Logical>,
    ) -> Option<(WindowId, Option<(WlSurface, Point<f64, Logical>)>)> {
        for placed in self.world.visible() {
            let Some(window) = self.windows.get(&placed.id) else {
                continue;
            };
            let border = if placed.fullscreen {
                0.0
            } else {
                self.border()
            };
            let content = placed.rect.inset(border);
            let origin = Point::from((content.x, content.y)) - window.geometry().loc.to_f64();
            let find = |kind| {
                window
                    .surface_under(at - origin, kind)
                    .map(|(s, p)| (s, p.to_f64() + origin))
            };
            if let Some(popup) = find(WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE) {
                return Some((placed.id, Some(popup)));
            }
            if placed.rect.contains(knead_core::Point { x: at.x, y: at.y }) {
                let kind = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
                return Some((placed.id, find(kind)));
            }
        }
        None
    }

    // Frames

    /// Ask for a frame. Nothing is drawn, and nothing wakes, without this.
    pub fn queue_redraw(&mut self) {
        if !self.redraw_queued {
            self.redraw_queued = true;
            self.gfx.request_redraw();
        }
    }

    fn redraw(&mut self) {
        let begun = Instant::now();
        self.redraw_queued = false;
        // After a rest, start with one ordinary frame instead of a big jump.
        let dt = self.last_frame.map_or(FRAME, |t| {
            begun.duration_since(t).min(Duration::from_millis(50))
        });
        let was_moving = self.world.animating();
        let moving = self.world.step(dt.as_secs_f64());
        self.last_frame = moving.then_some(begun);
        let relaid = std::mem::take(&mut self.layout_dirty);
        if relaid {
            self.configure_windows();
        }

        let items = self.scene();
        let scale = self.scale();
        let drawn = match self.gfx.draw(&items, scale) {
            Ok(drawn) => drawn,
            Err(error) => {
                warn!("{error:#}");
                false
            }
        };
        self.popups.cleanup();
        if was_moving || relaid {
            self.repoint();
        }
        if drawn {
            self.stats.frames += 1;
            self.release_apps();
            if moving {
                self.queue_redraw();
            }
        } else {
            self.start_frame_timer();
        }
        self.time_frame(begun.elapsed());
    }

    fn scene(&self) -> Vec<Item> {
        let look = &self.world.look;
        self.world
            .visible()
            .into_iter()
            .filter_map(|placed| {
                let window = self.windows.get(&placed.id)?;
                let border = (!placed.fullscreen).then_some(Border {
                    width: look.border,
                    colour: if placed.focused {
                        look.active_border
                    } else {
                        look.inactive_border
                    },
                });
                let r = placed.rect.inset(border.map_or(0.0, |b| b.width));
                Some(Item {
                    key: placed.id.0,
                    surface: window.toplevel()?.wl_surface().clone(),
                    rect: Rectangle::new((r.x, r.y).into(), (r.w, r.h).into()),
                    geometry: window.geometry(),
                    stretch: placed.moving,
                    alpha: placed.alpha,
                    border,
                })
            })
            .collect()
    }

    /// Tell the apps on screen they can draw again. Hidden ones are left to
    /// sleep.
    fn release_apps(&mut self) {
        let time = self.started.elapsed();
        for placed in self.world.visible() {
            if let Some(window) = self.windows.get(&placed.id) {
                window.send_frame(&self.output, time, None, |_, _| Some(self.output.clone()));
            }
        }
    }

    fn start_frame_timer(&mut self) {
        if self.frame_timer {
            return;
        }
        let timer = self
            .handle
            .insert_source(Timer::from_duration(FRAME), |_, _, state| {
                state.frame_timer = false;
                state.release_apps();
                if state.world.animating() {
                    state.queue_redraw();
                }
                TimeoutAction::Drop
            });
        self.frame_timer = timer.is_ok();
    }

    pub fn timer(
        &self,
        first: Duration,
        mut each: impl FnMut(&mut Self) -> TimeoutAction + 'static,
    ) -> Option<RegistrationToken> {
        self.handle
            .insert_source(Timer::from_duration(first), move |_, _, state| each(state))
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
        let stats = self.stats.clone();
        self.stats.cpu_ms_average = 0.0;
        self.stats.cpu_ms_worst = 0.0;
        self.timed_frames = 0;
        stats
    }
}

fn set(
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

/// Commands that reach past a nested window and act on the real login.
fn session_wide(command: &str) -> Option<&str> {
    command
        .split(|c: char| c.is_whitespace() || ";&|()'\"".contains(c))
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .find(|word| ["loginctl", "systemctl", "hyprctl", "breadlock"].contains(word))
}

fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KNEAD_CONFIG_DIR") {
        return Some(dir.into());
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(base.join("hypr"))
}

/// Reads the files BOS already has. Anything missing falls back to defaults.
fn load_config() -> (Vec<Bind>, Look) {
    let read = |name: &str| {
        let path = config_dir()?.join(name);
        std::fs::read_to_string(&path)
            .map_err(|e| warn!("{}: {e}", path.display()))
            .ok()
    };
    let mut binds = Vec::new();
    if let Some(text) = read("binds.json") {
        match config::parse_binds(&text) {
            Ok((good, skipped)) => {
                binds = good;
                for why in skipped {
                    warn!("binds.json, {why}");
                }
            }
            Err(error) => warn!("binds.json: {error}"),
        }
    }
    // The desktop outside keeps Super for itself.
    for bind in &mut binds {
        bind.mods = bind.mods.super_to_alt();
    }
    let look = read("settings.json")
        .and_then(|text| {
            config::parse_look(&text)
                .map_err(|e| warn!("settings.json: {e}"))
                .ok()
        })
        .unwrap_or_default();
    info!(
        binds = binds.len(),
        "config loaded, with Alt in place of Super"
    );
    (binds, look)
}

#[cfg(test)]
mod tests {
    use super::session_wide;

    #[test]
    fn nested_sessions_cannot_lock_the_real_one() {
        assert_eq!(session_wide("loginctl lock-session"), Some("loginctl"));
        assert_eq!(
            session_wide("sh -c 'sleep 1; /usr/bin/systemctl suspend'"),
            Some("systemctl")
        );
        assert_eq!(session_wide("kitty --title systemctl-notes"), None);
    }
}
