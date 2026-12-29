//! Puts Slint windows on layer-shell surfaces.
//!
//! Knead moves and shapes the panel, so nothing here animates: a surface is
//! drawn when its contents change and otherwise left alone. That suits
//! Slint's software renderer, which needs no graphics driver in this process.

use std::{cell::RefCell, rc::Rc, time::Duration};

use anyhow::{Context, Result};
use calloop::{
    EventLoop, LoopHandle, RegistrationToken,
    timer::{TimeoutAction, Timer},
};
use calloop_wayland_source::WaylandSource;
use knead_core::tree::Side;
use slint::{
    LogicalPosition, LogicalSize, PhysicalSize, PlatformError, SharedString,
    platform::{
        Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::{
            MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer,
        },
    },
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, QueueHandle,
        globals::registry_queue_init,
        protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};

mod drag;
mod sharp;
mod touch;

pub use drag::Payload;

thread_local! {
    static MADE: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Shared;

impl Platform for Shared {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        MADE.set(Some(window.clone()));
        Ok(window)
    }

    /// A blinking cursor would wake the whole desktop twice a second.
    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
    }
}

/// Makes a component, and returns the window Slint made for it.
pub fn component<T>(
    make: impl FnOnce() -> Result<T, PlatformError>,
) -> Result<(T, Rc<MinimalSoftwareWindow>)> {
    let made = make().map_err(|e| anyhow::anyhow!("{e}"))?;
    let window = MADE.take().context("Slint made no window")?;
    Ok((made, window))
}

/// Where a surface goes, measured from the edge that the bar is on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    /// Along the whole edge, keeping other windows out.
    Bar,
    /// Next to the bar, this far from its left or top end.
    Along(i32),
    /// Next to its other end.
    End,
    /// In the middle of the bottom edge.
    Bottom,
    /// Over everything, the bar too.
    Whole,
    /// Over the windows, this far from the left and top.
    At(i32, i32),
}

struct Surface {
    name: String,
    sharp: Option<sharp::Sharp>,
    scale: f64,
    layer: LayerSurface,
    window: Rc<MinimalSoftwareWindow>,
    pool: SlotPool,
    size: (u32, u32),
    place: Place,
    configured: bool,
}

pub trait App: Sized + 'static {
    fn message(&mut self, host: &mut Host<Self>, message: crate::Message);
    /// Escape was pressed on a surface.
    fn escape(&mut self, host: &mut Host<Self>);
}

pub struct Host<A: App> {
    pub app: Option<A>,
    pub handle: LoopHandle<'static, Host<A>>,
    qh: QueueHandle<Self>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    surfaces: Vec<Surface>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    touch: touch::Touch,
    typing_in: Option<wl_surface::WlSurface>,
    held: Modifiers,
    drags: drag::Drags,
    sender: crate::Sender,
    scaling: Option<sharp::Scaling>,
    /// The last one heard of, for surfaces to start with.
    scale: f64,
    /// The size of the screen being used, which panels open on.
    pub width: i32,
    pub height: i32,
    /// The edge that the bar is on.
    side: Side,
}

pub fn run<A: App>(
    messages: calloop::channel::Channel<crate::Message>,
    sender: crate::Sender,
    start: impl FnOnce(&mut Host<A>) -> Result<A>,
) -> Result<()> {
    slint::platform::set_platform(Box::new(Shared)).map_err(|e| anyhow::anyhow!("{e}"))?;
    let connection = Connection::connect_to_env().context("no Wayland display")?;
    let (globals, queue) = registry_queue_init::<Host<A>>(&connection)?;
    let qh = queue.handle();
    let mut events: EventLoop<Host<A>> = EventLoop::try_new()?;
    let mut host = Host {
        app: None,
        handle: events.handle(),
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh).context("layer-shell is not supported")?,
        shm: Shm::bind(&globals, &qh)?,
        drags: drag::Drags::new(&globals, &qh),
        sender,
        scaling: sharp::Scaling::new(&globals, &qh),
        scale: 1.0,
        qh,
        surfaces: Vec::new(),
        keyboard: None,
        pointer: None,
        touch: touch::Touch::default(),
        typing_in: None,
        held: Modifiers::default(),
        width: 1920,
        height: 1080,
        side: Side::Top,
    };
    // The screens have to be known before the first bar is made.
    let mut queue = queue;
    queue.roundtrip(&mut host)?;
    queue.roundtrip(&mut host)?;
    WaylandSource::new(connection, queue)
        .insert(events.handle())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let app = start(&mut host)?;
    host.app = Some(app);
    events
        .handle()
        .insert_source(messages, |event, (), host| {
            if let calloop::channel::Event::Msg(message) = event {
                host.with_app(|app, host| app.message(host, message));
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    loop {
        slint::platform::update_timers_and_animations();
        host.draw();
        let wait = slint::platform::duration_until_next_timer_update();
        events.dispatch(wait, &mut host)?;
        if !host.surfaces.iter().any(|s| s.place == Place::Bar) {
            return Ok(());
        }
    }
}

impl<A: App> Host<A> {
    pub fn with_app(&mut self, work: impl FnOnce(&mut A, &mut Self)) {
        if let Some(mut app) = self.app.take() {
            work(&mut app, self);
            self.app = Some(app);
        }
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The names of the screens there are.
    pub fn screens(&self) -> Vec<String> {
        let outputs = self.outputs.outputs();
        outputs
            .filter_map(|o| self.outputs.info(&o)?.name)
            .collect()
    }

    /// Deliver a message after a while.
    pub fn later(&mut self, wait: Duration, message: crate::Message) -> Option<RegistrationToken> {
        let mut message = Some(message);
        self.handle
            .insert_source(Timer::from_duration(wait), move |_, (), host| {
                if let Some(message) = message.take() {
                    host.with_app(|app, host| app.message(host, message));
                }
                TimeoutAction::Drop
            })
            .ok()
    }

    pub fn cancel(&mut self, timer: Option<RegistrationToken>) {
        if let Some(timer) = timer {
            self.handle.remove(timer);
        }
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.surfaces.iter().any(|s| s.name == name)
    }

    pub fn open(
        &mut self,
        name: impl Into<String>,
        window: &Rc<MinimalSoftwareWindow>,
        place: Place,
        size: (u32, u32),
        keyboard: bool,
    ) -> Result<()> {
        let name = name.into();
        let size = match place {
            // Its length is up to the screen.
            Place::Bar if self.upright() => (size.1, 0),
            _ => size,
        };
        let level = match place {
            Place::Whole | Place::At(..) => Layer::Overlay,
            _ => Layer::Top,
        };
        // A bar is named after its screen. The rest opens on the one in use.
        let screen = (place == Place::Bar).then(|| {
            let mut outputs = self.outputs.outputs();
            outputs.find(|o| {
                let info = self.outputs.info(o).and_then(|i| i.name);
                info.is_some_and(|n| name.strip_suffix(&n).is_some_and(|s| s.ends_with(' ')))
            })
        });
        let surface = self.compositor.create_surface(&self.qh);
        let sharp = self.scaling.as_ref().map(|s| s.watch(&surface, &self.qh));
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            level,
            Some(&name),
            screen.flatten().as_ref(),
        );
        if keyboard {
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        }
        match place {
            Place::Bar => layer.set_exclusive_zone(size.0.max(size.1) as i32),
            // Measured from the edges of the screen, not of the bar.
            Place::Whole | Place::At(..) => layer.set_exclusive_zone(-1),
            _ => {}
        }
        let surface = Surface {
            name,
            sharp,
            scale: self.scale,
            layer,
            window: window.clone(),
            pool: SlotPool::new((size.0.max(64) * size.1.max(16) * 4) as usize, &self.shm)?,
            size,
            place,
            configured: false,
        };
        use_scale(window, self.scale);
        surface.arrange(self.side);
        surface.layer.commit();
        self.surfaces.push(surface);
        window.request_redraw();
        Ok(())
    }

    pub fn upright(&self) -> bool {
        matches!(self.side, Side::Left | Side::Right)
    }

    /// Change how deep the bars are and which edge everything hangs from.
    pub fn set_bar(&mut self, depth: u32, side: Side) {
        let was = self.upright();
        let turned = self.side != side;
        self.side = side;
        let upright = self.upright();
        for s in &mut self.surfaces {
            let old = if was { s.size.0 } else { s.size.1 };
            let deeper = s.place == Place::Bar && (old != depth || was != upright);
            if deeper {
                s.size = match (upright, was == upright) {
                    (true, true) => (depth, s.size.1),
                    (false, true) => (s.size.0, depth),
                    // Not drawn before the screen says how long it is.
                    (true, false) => (depth, 0),
                    (false, false) => (0, depth),
                };
                s.layer.set_exclusive_zone(depth as i32);
            }
            if deeper || turned {
                s.arrange(side);
                s.layer.commit();
                s.window.request_redraw();
            }
        }
    }

    /// Move or resize. Knead animates the change.
    pub fn arrange(&mut self, name: &str, place: Place, size: (u32, u32)) {
        if let Some(s) = self.surfaces.iter_mut().find(|s| s.name == name)
            && (s.place, s.size) != (place, size)
        {
            let moved = s.size == size;
            (s.place, s.size) = (place, size);
            s.arrange(self.side);
            if moved && s.configured {
                s.layer.commit();
            } else {
                s.window.request_redraw();
            }
        }
    }

    pub fn close(&mut self, name: &str) {
        self.surfaces.retain(|s| {
            if s.name == name {
                s.window.dispatch_event(WindowEvent::PointerExited);
                if self.drags.started_from(&s.layer) {
                    s.layer.wl_surface().attach(None, 0, 0);
                    s.layer.commit();
                }
            }
            s.name != name
        });
    }

    fn rescaled(&mut self, surface: &wl_surface::WlSurface, scale: f64) {
        self.scale = scale;
        let mut surfaces = self.surfaces.iter_mut();
        if let Some(s) = surfaces.find(|s| s.layer.wl_surface() == surface) {
            s.scale = scale;
            use_scale(&s.window, scale);
        }
    }

    fn draw(&mut self) {
        for s in &mut self.surfaces {
            if s.configured && s.size.0 > 0 && s.size.1 > 0 {
                s.draw();
            }
        }
    }

    fn of(&self, surface: &wl_surface::WlSurface) -> Option<&Surface> {
        self.surfaces
            .iter()
            .find(|s| s.layer.wl_surface() == surface)
    }

    fn key(&mut self, event: &KeyEvent, make: impl Fn(SharedString) -> WindowEvent, press: bool) {
        if press && event.keysym == Keysym::Escape {
            return self.with_app(App::escape);
        }
        let Some(surface) = self.typing_in.clone().and_then(|s| {
            let s = self.of(&s)?;
            Some(s.window.clone())
        }) else {
            return;
        };
        if let Some(text) = text_of(event) {
            surface.dispatch_event(make(text));
        }
    }
}

impl Surface {
    fn arrange(&self, side: Side) {
        let upright = matches!(side, Side::Left | Side::Right);
        let edge = match side {
            Side::Top => Anchor::TOP,
            Side::Bottom => Anchor::BOTTOM,
            Side::Left => Anchor::LEFT,
            Side::Right => Anchor::RIGHT,
        };
        let (start, end) = match upright {
            true => (Anchor::TOP, Anchor::BOTTOM),
            false => (Anchor::LEFT, Anchor::RIGHT),
        };
        let (anchor, (left, top)) = match self.place {
            Place::Whole => (Anchor::all(), (0, 0)),
            Place::At(x, y) => (Anchor::TOP | Anchor::LEFT, (x, y)),
            Place::Bar => (edge | start | end, (0, 0)),
            Place::Along(far) if upright => (edge | start, (0, far)),
            Place::Along(far) => (edge | start, (far, 0)),
            Place::End => (edge | end, (0, 0)),
            Place::Bottom => (Anchor::BOTTOM, (0, 0)),
        };
        self.layer.set_anchor(anchor);
        self.layer.set_margin(top, 0, 0, left);
        let (w, h) = match self.place {
            Place::Bar if upright => (self.size.0, 0),
            Place::Bar => (0, self.size.1),
            Place::Whole => (0, 0),
            _ => self.size,
        };
        self.layer.set_size(w, h);
    }

    fn draw(&mut self) {
        let (size, scale) = (self.size, self.scale);
        let (w, h) = (sharp::pixels(size.0, scale), sharp::pixels(size.1, scale));
        self.window.set_size(PhysicalSize::new(w, h));
        let sharp = &self.sharp;
        let (layer, pool) = (&self.layer, &mut self.pool);
        self.window.draw_if_needed(|renderer| {
            let (w, h) = (w as i32, h as i32);
            // Slint writes red first, which Wayland calls ABGR.
            let made = pool.create_buffer(w, h, w * 4, wl_shm::Format::Abgr8888);
            let Ok((buffer, bytes)) = made else {
                tracing::warn!("no memory to draw with");
                return;
            };
            paint(renderer, bytes, w as u32);
            if buffer.attach_to(layer.wl_surface()).is_ok() {
                if let Some(sharp) = sharp {
                    sharp.fill(size);
                }
                layer.wl_surface().damage_buffer(0, 0, w, h);
                layer.commit();
            }
        });
    }
}

fn use_scale(window: &MinimalSoftwareWindow, scale: f64) {
    let scale_factor = scale as f32;
    if window.scale_factor() != scale_factor {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.request_redraw();
    }
}

/// Lay a window out this wide, as tall as it was, so its parts can be measured.
pub fn widen(window: &MinimalSoftwareWindow, width: u32) {
    let height = window.size().to_logical(window.scale_factor()).height;
    window.set_size(LogicalSize::new(width as f32, height.max(1.0)));
}

fn paint(renderer: &SoftwareRenderer, bytes: &mut [u8], width: u32) {
    bytes.fill(0);
    // SAFETY: a pixel is four plain bytes, valid whatever they hold.
    let (_, pixels, _) = unsafe { bytes.align_to_mut::<PremultipliedRgbaColor>() };
    renderer.render(pixels, width as usize);
}

fn text_of(event: &KeyEvent) -> Option<SharedString> {
    let key = match event.keysym {
        Keysym::Return | Keysym::KP_Enter => Key::Return,
        Keysym::BackSpace => Key::Backspace,
        Keysym::Tab => Key::Tab,
        Keysym::ISO_Left_Tab => Key::Backtab,
        Keysym::Delete => Key::Delete,
        Keysym::Up => Key::UpArrow,
        Keysym::Down => Key::DownArrow,
        Keysym::Left => Key::LeftArrow,
        Keysym::Right => Key::RightArrow,
        Keysym::Home => Key::Home,
        Keysym::End => Key::End,
        Keysym::Page_Up => Key::PageUp,
        Keysym::Page_Down => Key::PageDown,
        Keysym::Shift_L | Keysym::Shift_R => Key::Shift,
        Keysym::Control_L | Keysym::Control_R => Key::Control,
        Keysym::Alt_L | Keysym::Alt_R => Key::Alt,
        Keysym::Super_L | Keysym::Super_R => Key::Meta,
        other => {
            // With Ctrl held, the text is a control code. Slint wants the letter.
            let c = other.key_char()?;
            return (!c.is_control()).then(|| c.to_string().into());
        }
    };
    Some(key.into())
}

impl<A: App> CompositorHandler for Host<A> {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl<A: App> OutputHandler for Host<A> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        let _ = self.sender.send(crate::Message::Screens);
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        let _ = self.sender.send(crate::Message::Screens);
    }
}

impl<A: App> LayerShellHandler for Host<A> {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surfaces.retain(|s| s.layer != *layer);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(s) = self.surfaces.iter_mut().find(|s| s.layer == *layer) else {
            return;
        };
        let (w, h) = configure.new_size;
        if s.place == Place::Bar {
            let or = |new, old| if new > 0 { new } else { old };
            s.size = (or(w, s.size.0), or(h, s.size.1));
        }
        if s.place == Place::Whole && w > 0 && h > 0 {
            s.size = (w, h);
        }
        s.configured = true;
        s.window.request_redraw();
    }
}

impl<A: App> SeatHandler for Host<A> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            let repeat = Box::new(|host: &mut Self, _: &wl_keyboard::WlKeyboard, event| {
                host.key(&event, |text| WindowEvent::KeyPressRepeated { text }, true);
            });
            self.keyboard = self
                .seats
                .get_keyboard_with_repeat(qh, &seat, None, self.handle.clone(), repeat)
                .ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
            self.drags.seat(qh, &seat);
        }
        if capability == Capability::Touch {
            self.touch.device = self.seats.get_touch(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard => self.keyboard = None,
            Capability::Pointer => self.pointer = None,
            Capability::Touch => self.touch = touch::Touch::default(),
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<A: App> KeyboardHandler for Host<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.typing_in = Some(surface.clone());
        if let Some(s) = self.of(surface) {
            s.window
                .dispatch_event(WindowEvent::WindowActiveChanged(true));
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(s) = self.of(surface) {
            s.window
                .dispatch_event(WindowEvent::WindowActiveChanged(false));
        }
        self.typing_in = None;
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(&event, |text| WindowEvent::KeyPressed { text }, true);
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(&event, |text| WindowEvent::KeyPressRepeated { text }, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(&event, |text| WindowEvent::KeyReleased { text }, false);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.held = modifiers;
    }
}

impl<A: App> PointerHandler for Host<A> {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let Some(window) = self.of(&event.surface).map(|s| s.window.clone()) else {
                continue;
            };
            if let PointerEventKind::Press { serial, .. } = event.kind {
                self.drags.press = Some((serial, event.surface.clone()));
            }
            let position = LogicalPosition::new(event.position.0 as f32, event.position.1 as f32);
            let which = |button| match button {
                0x110 => PointerEventButton::Left,
                0x111 => PointerEventButton::Right,
                0x112 => PointerEventButton::Middle,
                _ => PointerEventButton::Other,
            };
            window.dispatch_event(match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    WindowEvent::PointerMoved { position }
                }
                PointerEventKind::Leave { .. } => WindowEvent::PointerExited,
                PointerEventKind::Press { button, .. } => WindowEvent::PointerPressed {
                    position,
                    button: which(button),
                },
                PointerEventKind::Release { button, .. } => WindowEvent::PointerReleased {
                    position,
                    button: which(button),
                },
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => WindowEvent::PointerScrolled {
                    position,
                    delta_x: -horizontal.absolute as f32 * 3.0,
                    delta_y: -vertical.absolute as f32 * 3.0,
                },
            });
        }
    }
}

impl<A: App> ShmHandler for Host<A> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl<A: App> ProvidesRegistryState for Host<A> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(@<A: App> Host<A>);
delegate_output!(@<A: App> Host<A>);
delegate_shm!(@<A: App> Host<A>);
delegate_seat!(@<A: App> Host<A>);
delegate_keyboard!(@<A: App> Host<A>);
delegate_pointer!(@<A: App> Host<A>);
delegate_layer!(@<A: App> Host<A>);
delegate_registry!(@<A: App> Host<A>);
