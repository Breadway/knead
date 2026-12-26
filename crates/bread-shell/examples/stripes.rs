//! For tests: a window of black and white stripes, one screen pixel wide. If
//! anything stretches it, the stripes turn grey.

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_output, delegate_registry, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, Dispatch, QueueHandle, delegate_noop,
        globals::registry_queue_init,
        protocol::{wl_output, wl_shm, wl_surface},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

struct Stripes {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    viewport: WpViewport,
    size: (u32, u32),
    /// In 120ths.
    scale: u32,
    done: bool,
}

fn main() {
    let connection = Connection::connect_to_env().expect("no display");
    let (globals, mut queue) = registry_queue_init::<Stripes>(&connection).expect("no registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("no compositor");
    let shell = XdgShell::bind(&globals, &qh).expect("no windows");
    let shm = Shm::bind(&globals, &qh).expect("no shm");
    let scales: WpFractionalScaleManagerV1 = globals.bind(&qh, 1..=1, ()).expect("no scales");
    let viewports: WpViewporter = globals.bind(&qh, 1..=1, ()).expect("no viewports");
    let surface = compositor.create_surface(&qh);
    scales.get_fractional_scale(&surface, &qh, ());
    let viewport = viewports.get_viewport(&surface, &qh, ());
    let window = shell.create_window(surface, WindowDecorations::None, &qh);
    window.set_title("stripes");
    window.commit();
    let mut stripes = Stripes {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).expect("no memory"),
        shm,
        window,
        viewport,
        size: (0, 0),
        scale: 120,
        done: false,
    };
    while !stripes.done {
        queue
            .blocking_dispatch(&mut stripes)
            .expect("lost the display");
    }
}

impl Stripes {
    fn draw(&mut self) {
        if self.size.0 == 0 {
            return;
        }
        // Rounded half up, as the protocol asks.
        let pixels = |n: u32| ((n * self.scale + 60) / 120) as i32;
        let (w, h) = (pixels(self.size.0), pixels(self.size.1));
        let (buffer, bytes) = self
            .pool
            .create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888)
            .expect("no buffer");
        for (i, pixel) in bytes.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            // Across in the top half, down in the bottom half.
            let n = if y < h / 2 { x } else { y };
            pixel.fill(if n % 2 == 0 { 0 } else { 255 });
        }
        let surface = self.window.wl_surface();
        buffer.attach_to(surface).expect("no buffer");
        self.viewport
            .set_destination(self.size.0 as i32, self.size.1 as i32);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        println!("{w}x{h} at {}", f64::from(self.scale) / 120.0);
    }
}

impl WindowHandler for Stripes {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.done = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let side = |n: Option<std::num::NonZeroU32>, usual| n.map_or(usual, |n| n.get());
        let (w, h) = configure.new_size;
        self.size = (side(w, 401), side(h, 301));
        self.draw();
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for Stripes {
    fn event(
        stripes: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            stripes.scale = scale;
            stripes.draw();
        }
    }
}

impl CompositorHandler for Stripes {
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

impl OutputHandler for Stripes {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for Stripes {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Stripes {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_compositor!(Stripes);
delegate_output!(Stripes);
delegate_shm!(Stripes);
delegate_xdg_shell!(Stripes);
delegate_xdg_window!(Stripes);
delegate_registry!(Stripes);
delegate_noop!(Stripes: WpFractionalScaleManagerV1);
delegate_noop!(Stripes: WpViewporter);
delegate_noop!(Stripes: WpViewport);
