//! Runs Knead on a real screen, through the kernel's display interface.

use std::os::fd::OwnedFd;

use anyhow::{Context, Result, anyhow, bail};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            dmabuf::Dmabuf,
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier,
            compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            Bind, ExportMem, ImportDma, ImportMem, ImportMemWl, Offscreen,
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTexture},
        },
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        drm::control::{Device as _, ModeTypeFlags, connector, crtc},
        wayland_server::protocol::wl_shm,
    },
    utils::{DeviceFd, Physical, Rectangle, Size, Transform},
};
use tracing::{info, warn};

use crate::{
    CLEAR,
    scene::{Effects, Item, SceneBuilder},
    shaders::Rows,
    timer::GpuTimer,
};

type Compositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// A size, and a refresh rate in Hz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WantedMode {
    pub width: u16,
    pub height: u16,
    pub rate: f64,
}

pub struct Screen {
    device: DrmDevice,
    compositor: Compositor,
    renderer: GlesRenderer,
    scene: SceneBuilder,
    timer: Option<GpuTimer>,
    node: Option<u64>,
    mode: Mode,
    pub scale: f64,
    /// A frame is on its way to the screen.
    pending: bool,
    active: bool,
}

/// The first row of these framebuffers is the top of the screen.
const ROWS: Rows = Rows { sign: 1, offset: 0 };

fn name_of(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

/// The built-in screen if there is one, or else the first that is plugged in.
fn pick(device: &DrmDevice) -> Result<(connector::Info, crtc::Handle)> {
    let all = device.resource_handles()?;
    let mut found: Vec<connector::Info> = all
        .connectors()
        .iter()
        .filter_map(|c| device.get_connector(*c, true).ok())
        .filter(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
        .collect();
    let built_in = |c: &connector::Info| {
        use connector::Interface;
        matches!(
            c.interface(),
            Interface::EmbeddedDisplayPort | Interface::LVDS | Interface::DSI
        )
    };
    found.sort_by_key(|c| !built_in(c));
    for info in found {
        let now = info
            .current_encoder()
            .and_then(|e| device.get_encoder(e).ok()?.crtc());
        let possible = info
            .encoders()
            .iter()
            .filter_map(|e| device.get_encoder(*e).ok())
            .flat_map(|e| all.filter_crtcs(e.possible_crtcs()));
        if let Some(crtc) = now.into_iter().chain(possible).next() {
            return Ok((info, crtc));
        }
    }
    bail!("no screen is plugged in")
}

impl Screen {
    /// `fd` is the graphics card, opened through the login session. `wanted`
    /// is asked for the screen's settings by its name.
    pub fn open(
        fd: OwnedFd,
        wanted: impl FnOnce(&str) -> (Option<WantedMode>, f64),
    ) -> Result<(Self, Output, DrmDeviceNotifier)> {
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (mut device, notifier) =
            DrmDevice::new(fd.clone(), true).context("could not use the graphics card")?;
        let gbm = GbmDevice::new(fd)?;
        // SAFETY: the card stays open for as long as `gbm` and its copies.
        let display = unsafe { EGLDisplay::new(gbm.clone()) }?;
        let card = EGLDevice::device_for_display(&display)?;
        if card.is_software() {
            warn!("drawing without a graphics chip, which will be slow");
        }
        let node = card.try_get_render_node().ok().flatten();
        let context = EGLContext::new(&display)?;
        // SAFETY: the context is new, and only used on this thread.
        let mut renderer = unsafe { GlesRenderer::new(context) }?;

        let (info, crtc) = pick(&device)?;
        let name = name_of(&info);
        let (wish, scale) = wanted(&name);
        let preferred = info
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .or(info.modes().first())
            .context("the screen has no modes")?;
        let close = |m: &&smithay::reexports::drm::control::Mode| {
            let rate = f64::from(Mode::from(**m).refresh) / 1000.0;
            wish.is_some_and(|w| m.size() == (w.width, w.height) && (rate - w.rate).abs() < 1.0)
        };
        let chosen = *info.modes().iter().find(close).unwrap_or(preferred);
        let mode = Mode::from(chosen);
        info!(
            "using {name} at {}x{}, {:.2} Hz",
            mode.size.w,
            mode.size.h,
            f64::from(mode.refresh) / 1000.0
        );

        let (w, h) = info.size().unwrap_or((0, 0));
        let output = Output::new(
            name,
            PhysicalProperties {
                size: (w as i32, h as i32).into(),
                subpixel: Subpixel::Unknown,
                make: "Unknown".into(),
                model: "Unknown".into(),
                serial_number: "Unknown".into(),
            },
        );
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Fractional(scale)),
            Some((0, 0).into()),
        );

        let surface = device.create_surface(crtc, chosen, &[info.handle()])?;
        // Overlay planes save little here, and some drivers get them wrong.
        let mut planes = device.planes(&crtc)?;
        planes.overlay.clear();
        let formats = renderer.egl_context().dmabuf_render_formats().clone();
        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
        let compositor = Compositor::new(
            &output,
            surface,
            Some(planes),
            GbmAllocator::new(gbm.clone(), flags),
            GbmFramebufferExporter::new(gbm.clone(), node.into()),
            [
                Fourcc::Xrgb8888,
                Fourcc::Xbgr8888,
                Fourcc::Argb8888,
                Fourcc::Abgr8888,
            ],
            formats,
            device.cursor_size(),
            Some(gbm),
        )
        .map_err(|e| anyhow!("could not set up the screen: {e}"))?;
        let scene = SceneBuilder::new(&mut renderer).context("a shader did not compile")?;
        let timer = GpuTimer::new(&mut renderer);
        let screen = Self {
            device,
            compositor,
            renderer,
            scene,
            timer,
            node: node.map(|n| n.dev_id()),
            mode,
            scale,
            pending: false,
            active: true,
        };
        Ok((screen, output, notifier))
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether a frame can be drawn now. If not, [`Self::presented`] or
    /// [`Self::resume`] will come first.
    pub fn ready(&self) -> bool {
        self.active && !self.pending
    }

    /// A frame is on its way, so another will be asked for.
    pub fn busy(&self) -> bool {
        self.active && self.pending
    }

    /// The last frame is on the screen.
    pub fn presented(&mut self) {
        self.pending = false;
        if let Err(error) = self.compositor.frame_submitted() {
            warn!("a frame was lost: {error}");
        }
    }

    /// Another console has the screen now.
    pub fn pause(&mut self) {
        self.active = false;
        self.device.pause();
    }

    pub fn resume(&mut self) -> Result<()> {
        self.device.activate(false)?;
        if self.pending {
            // Its answer went missing with the screen.
            self.presented();
        }
        self.compositor.reset_state()?;
        self.active = true;
        Ok(())
    }

    pub fn set_effects(&mut self, effects: Effects) {
        if self.scene.effects != effects {
            self.scene.effects = effects;
            self.compositor.reset_buffers();
        }
    }

    pub(crate) fn scene(&mut self) -> (&mut SceneBuilder, &mut GlesRenderer) {
        (&mut self.scene, &mut self.renderer)
    }

    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        let timer = self.timer.as_mut()?;
        self.renderer.with_context(|_| timer.take()).ok()
    }

    pub fn shm_formats(&self) -> Vec<wl_shm::Format> {
        self.renderer.shm_formats().collect()
    }

    pub fn dmabuf_formats(&self) -> (FormatSet, Option<u64>) {
        (self.renderer.dmabuf_formats(), self.node)
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }

    pub(crate) fn import(&mut self, pixels: &[u8], size: (i32, i32)) -> Result<GlesTexture> {
        let size = size.into();
        Ok(self
            .renderer
            .import_memory(pixels, Fourcc::Abgr8888, size, false)?)
    }

    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        if !self.ready() {
            return Ok(false);
        }
        let size = self.mode.size;
        if let Some(picture) = picture {
            *picture = Some(self.photograph(items, scale, size)?);
        }
        let elements = self
            .scene
            .build(&mut self.renderer, items, scale, size, ROWS);
        if let Some(timer) = &mut self.timer {
            self.renderer.with_context(|_| timer.begin())?;
        }
        // An app that fills the screen can be shown without drawing it again.
        let flags =
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
        let changed = {
            let frame = self
                .compositor
                .render_frame(&mut self.renderer, &elements, CLEAR, flags)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            if frame.needs_sync()
                && let PrimaryPlaneElement::Swapchain(element) = &frame.primary_element
            {
                let _ = element.sync.wait();
            }
            !frame.is_empty
        };
        if let Some(timer) = &mut self.timer {
            self.renderer.with_context(|_| timer.end(changed))?;
        }
        if changed {
            self.compositor
                .queue_frame(())
                .map_err(|e| anyhow!("could not show the frame: {e}"))?;
            self.pending = true;
        }
        Ok(changed)
    }

    /// Draw everything but the pointer to one side, and read it back: rows
    /// from the top, blue first.
    fn photograph(
        &mut self,
        items: &[Item],
        scale: f64,
        size: Size<i32, Physical>,
    ) -> Result<Vec<u8>> {
        let items: Vec<Item> = items
            .iter()
            .filter(|i| !matches!(i, Item::Pointer(_)))
            .cloned()
            .collect();
        let renderer = &mut self.renderer;
        let elements = self.scene.build(renderer, &items, scale, size, ROWS);
        let area = (size.w, size.h).into();
        let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, area)?;
        let mut target = renderer.bind(&mut texture)?;
        OutputDamageTracker::new(size, scale, Transform::Normal)
            .render_output(renderer, &mut target, 0, &elements, CLEAR)
            .map_err(|e| anyhow!("drawing failed: {e}"))?;
        let region = Rectangle::from_size(area);
        let copy = renderer.copy_framebuffer(&target, region, Fourcc::Argb8888)?;
        Ok(renderer.map_texture(&copy)?.to_vec())
    }
}
