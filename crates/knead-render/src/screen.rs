//! Runs Knead on real screens, through the kernel's display interface.

use std::{collections::HashMap, os::fd::OwnedFd};

use crate::vulkan::Vulkan;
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
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmNode, VrrSupport,
            compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            Bind, Color32F, Texture, damage::OutputDamageTracker, element::Id, gles::GlesRenderer,
            utils::CommitCounter,
        },
    },
    output::{Mode, Output, OutputModeSource, PhysicalProperties, Subpixel},
    reexports::{
        drm::control::{
            Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags, connector, crtc,
            property,
        },
        drm::node::NodeType,
        wayland_server::protocol::wl_shm,
    },
    utils::{DeviceFd, Physical, Point, Rectangle, Scale, Size, Transform},
};
use tracing::{info, warn};

use crate::{
    colour::{HdrDisplay, HdrOutputMetadata, clear_to_hdr, parse_edid_hdr},
    gfx::Gfx,
    nested::Job,
    scene::{Drawable, Effects, Final, Item, Picture, SceneBuilder},
    shaders::Rows,
    timing,
    tint::{self, Matrix, Tint},
};

type Compositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// Width and height, in the screen's own pixels.
pub type PixelSize = (u16, u16);

/// A screen that is plugged in, and what it can show.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub name: String,
    pub built_in: bool,
    /// The mode it is made for.
    pub best: PixelSize,
    pub sizes: Vec<PixelSize>,
    /// Every size and rate, best first.
    pub modes: Vec<(PixelSize, f64)>,
    /// What it can show of HDR, if it is an HDR screen.
    pub hdr: Option<HdrDisplay>,
}

/// One picture, and the screens that show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The screen the picture belongs to.
    pub main: String,
    pub picture: PixelSize,
    pub scale: f64,
    pub screens: Vec<Wanted>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub size: PixelSize,
    /// In Hz. Without one, the best there is at this size.
    pub rate: Option<f64>,
    /// How the screen is turned. `size` is what it has when it is not.
    pub turn: Transform,
    pub vary: Vary,
    /// Show HDR10, when the screen supports it.
    pub hdr: bool,
}

/// When a screen may wait for a picture instead of showing one at a fixed rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Vary {
    #[default]
    Never,
    /// While an app fills the screen.
    Fullscreen,
    Always,
}

/// One screen, and the frames on their way to it.
struct Head<R: Gfx> {
    name: String,
    /// The main screen of the picture it shows.
    main: String,
    mode: DrmMode,
    compositor: Compositor,
    pending: bool,
    connector: connector::Handle,
    vary: Vary,
    /// What this screen can show of HDR, and whether it is showing it now.
    hdr_display: Option<HdrDisplay>,
    hdr_capable: bool,
    hdr: bool,
    /// Where an HDR picture is drawn before the PQ pass.
    hdr_target: Option<HdrTarget<R>>,
    /// It missed the last picture, so it needs another.
    stale: bool,
    /// Set when the picture does not fill it or it is turned, so that the
    /// picture is drawn to one side first.
    placed: Option<Placed<R>>,
}

struct HdrTarget<R: Gfx> {
    texture: R::TextureId,
    damage: OutputDamageTracker,
    id: Id,
    commit: CommitCounter,
}

struct Placed<R: Gfx> {
    texture: R::TextureId,
    damage: OutputDamageTracker,
    turn: Transform,
    id: Id,
    commit: CommitCounter,
}

/// A picture, and what is kept from one frame of it to the next.
struct Shown<R: Gfx> {
    plan: Plan,
    scene: SceneBuilder<R>,
}

trait ScreenRenderer: Gfx {
    fn create(fd: &DrmDeviceFd, gbm: &GbmDevice<DrmDeviceFd>) -> Result<(Self, Option<DrmNode>)>
    where
        Self: Sized;
}

impl ScreenRenderer for GlesRenderer {
    fn create(_fd: &DrmDeviceFd, gbm: &GbmDevice<DrmDeviceFd>) -> Result<(Self, Option<DrmNode>)> {
        // SAFETY: the card stays open for as long as `gbm` and its copies.
        let display = unsafe { EGLDisplay::new(gbm.clone()) }?;
        let card = EGLDevice::device_for_display(&display)?;
        if card.is_software() {
            warn!("drawing without a graphics chip, which will be slow");
        }
        let node = card.try_get_render_node().ok().flatten();
        let context = EGLContext::new(&display)?;
        // SAFETY: the context is new, and only used on this thread.
        let renderer = unsafe { GlesRenderer::new(context) }?;
        Ok((renderer, node))
    }
}

impl ScreenRenderer for Vulkan {
    fn create(fd: &DrmDeviceFd, _gbm: &GbmDevice<DrmDeviceFd>) -> Result<(Self, Option<DrmNode>)> {
        let primary = DrmNode::from_file(fd).ok();
        let node = primary.and_then(|node| {
            node.node_with_type(NodeType::Render)
                .and_then(|render| render.ok())
                .or(Some(node))
        });
        let id = node.map(|node| node.dev_id());
        let renderer = Vulkan::new(id).context("could not use Vulkan on this screen")?;
        Ok((renderer, node))
    }
}

pub(crate) struct ScreenOf<R: Gfx> {
    device: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    /// Before the renderer, which their buffers belong to.
    heads: Vec<Head<R>>,
    shown: Vec<Shown<R>>,
    effects: Effects,
    renderer: R,
    /// Linear BT.2020 to HDR10 PQ, made when first needed.
    final_program: Option<R::Final>,
    timer: Option<R::Timer>,
    node: Option<DrmNode>,
    active: bool,
    /// How the colours of each picture are changed, for night light.
    tints: HashMap<String, Matrix>,
    /// The graphics chip cannot, so it is drawn.
    drawn_tints: HashMap<String, Tint>,
    /// Nobody is there, so nothing is shown.
    dark: bool,
}

/// The first row of these framebuffers is the top of the screen.
const ROWS: Rows = Rows { sign: 1, offset: 0 };

fn name_of(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

fn usable(info: &connector::Info) -> impl Iterator<Item = &DrmMode> {
    let whole = |m: &&DrmMode| !m.flags().contains(ModeFlags::INTERLACE);
    info.modes().iter().filter(whole)
}

fn rate_of(mode: &DrmMode) -> f64 {
    f64::from(Mode::from(*mode).refresh) / 1000.0
}

/// The mode of this size that is closest to what was asked for.
fn mode_for(info: &connector::Info, wanted: &Wanted) -> Option<DrmMode> {
    let fits: Vec<&DrmMode> = usable(info).filter(|m| m.size() == wanted.size).collect();
    let asked = wanted.rate.and_then(|rate| {
        let close = |m: &&&DrmMode| (rate_of(m) - rate).abs() < 1.0;
        fits.iter().find(close)
    });
    let preferred = || {
        let is = |m: &&&DrmMode| m.mode_type().contains(ModeTypeFlags::PREFERRED);
        fits.iter().find(is)
    };
    let fastest = || fits.iter().max_by(|a, b| rate_of(a).total_cmp(&rate_of(b)));
    asked.or_else(preferred).or_else(fastest).map(|m| **m)
}

fn plugged_in(device: &impl ControlDevice) -> Result<Vec<connector::Info>> {
    let all = device.resource_handles()?;
    let read = |c: &connector::Handle| device.get_connector(*c, true).ok();
    let found = all.connectors().iter().filter_map(read);
    Ok(found
        .filter(|c| c.state() == connector::State::Connected && usable(c).next().is_some())
        .collect())
}

/// Whether every screen already shows what is planned, and no other one is on.
/// Then none has to go dark for a moment, such as after logging in.
fn is_set_up(device: &impl ControlDevice, infos: &[connector::Info], plans: &[Plan]) -> bool {
    let Ok(all) = device.resource_handles() else {
        return false;
    };
    let shows = |crtc: &crtc::Handle| device.get_crtc(*crtc).ok()?.mode();
    let on = all.crtcs().iter().filter(|c| shows(c).is_some()).count();
    let mut used = Vec::new();
    let mut wanted = plans.iter().flat_map(|p| &p.screens);
    wanted.all(|wanted| {
        let info = infos.iter().find(|i| name_of(i) == wanted.name);
        let crtc = info.and_then(|i| device.get_encoder(i.current_encoder()?).ok()?.crtc());
        let (Some(info), Some(crtc)) = (info, crtc) else {
            return false;
        };
        let new = !used.contains(&crtc);
        used.push(crtc);
        new && shows(&crtc).is_some() && shows(&crtc) == mode_for(info, wanted)
    }) && on == used.len()
}

fn hdr_of(
    card: &impl smithay::reexports::drm::control::Device,
    info: &connector::Info,
) -> Option<HdrDisplay> {
    let props = card.get_properties(info.handle()).ok()?;
    let (mut metadata, mut colorspace, mut edid) = (false, false, None);
    for (handle, raw) in props.iter() {
        let Ok(meta) = card.get_property(*handle) else {
            continue;
        };
        match meta.name().to_bytes() {
            b"HDR_OUTPUT_METADATA" => metadata = true,
            b"Colorspace" => {
                if let property::ValueType::Enum(values) = meta.value_type() {
                    colorspace = values
                        .values()
                        .1
                        .iter()
                        .any(|value| value.name().to_bytes() == b"BT2020_RGB");
                }
            }
            b"EDID" => {
                if let property::Value::Blob(id) = meta.value_type().convert_value(*raw) {
                    edid = card.get_property_blob(id).ok();
                }
            }
            _ => {}
        }
    }
    if !metadata || !colorspace {
        return None;
    }
    parse_edid_hdr(&edid?)
}

/// Tell the screen's connector how to read the pixels it is sent.
fn set_hdr_props(
    card: &impl smithay::reexports::drm::control::Device,
    conn: connector::Handle,
    display: HdrDisplay,
    on: bool,
) -> Result<()> {
    let props = card.get_properties(conn)?;
    let find = |name: &[u8]| {
        props.iter().find_map(|(handle, raw)| {
            let meta = card.get_property(*handle).ok()?;
            (meta.name().to_bytes() == name).then_some((*handle, *raw, meta))
        })
    };
    if let Some((handle, _, meta)) = find(b"max bpc") {
        let ten =
            matches!(meta.value_type(), property::ValueType::UnsignedRange(_, max) if max >= 10);
        if ten {
            card.set_property(conn, handle, 10)?;
        }
    }
    if let Some((handle, _, meta)) = find(b"Colorspace") {
        let value = if on {
            meta.value_type()
                .convert_value(0)
                .as_enum()
                .map(|_| ())
                .and_then(|_| match meta.value_type() {
                    property::ValueType::Enum(values) => values
                        .values()
                        .1
                        .iter()
                        .find(|v| v.name().to_bytes() == b"BT2020_RGB")
                        .map(|v| v.value()),
                    _ => None,
                })
                .context("it has no BT.2020 colour space")?
        } else {
            0
        };
        card.set_property(conn, handle, value)?;
    }
    if let Some((handle, _, _)) = find(b"HDR_OUTPUT_METADATA") {
        if on {
            let blob: u64 = card
                .create_property_blob(&HdrOutputMetadata::hdr10(display))?
                .into();
            let done = card.set_property(conn, handle, blob);
            let _ = card.destroy_property_blob(blob);
            done?;
        } else {
            card.set_property(conn, handle, 0)?;
        }
    }
    Ok(())
}

fn describe(card: &impl smithay::reexports::drm::control::Device, info: &connector::Info) -> Found {
    use connector::Interface;
    let mut sizes: Vec<PixelSize> = usable(info).map(DrmMode::size).collect();
    let preferred = usable(info).find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED));
    let best = preferred.map_or(sizes[0], DrmMode::size);
    sizes.sort_unstable();
    sizes.dedup();
    let mut modes: Vec<_> = usable(info).map(|m| (m.size(), rate_of(m))).collect();
    let area = |(w, h): PixelSize| u32::from(w) * u32::from(h);
    modes.sort_by(|a, b| {
        let first = (b.0 == best).cmp(&(a.0 == best));
        let larger = area(b.0).cmp(&area(a.0));
        first.then(larger).then(b.1.total_cmp(&a.1))
    });
    modes.dedup();
    Found {
        name: name_of(info),
        built_in: matches!(
            info.interface(),
            Interface::EmbeddedDisplayPort | Interface::LVDS | Interface::DSI
        ),
        best,
        sizes,
        modes,
        hdr: hdr_of(card, info),
    }
}

impl<R: Gfx> ScreenOf<R> {
    /// `fd` is the graphics card, opened through the login session. `plan` is
    /// asked what to do with the screens that are plugged in.
    fn open_with_plans(fd: DrmDeviceFd, plans: Vec<Plan>) -> Result<(Self, DrmDeviceNotifier)>
    where
        R: ScreenRenderer,
    {
        let infos = plugged_in(&fd)?;
        let keep = is_set_up(&fd, &infos, &plans);
        info!(keep, "opening the screens");
        let (device, notifier) =
            DrmDevice::new(fd.clone(), !keep).context("could not use the graphics card")?;
        let gbm = GbmDevice::new(fd.clone())?;
        let (mut renderer, node) = R::create(&fd, &gbm)?;
        let timer = renderer.new_timer();
        let mut screen = Self {
            device,
            gbm,
            heads: Vec::new(),
            shown: Vec::new(),
            effects: Effects::default(),
            renderer,
            final_program: None,
            timer,
            node,
            active: true,
            tints: HashMap::new(),
            drawn_tints: HashMap::new(),
            dark: false,
        };
        if plans.is_empty() {
            bail!("no screen is plugged in");
        }
        screen.use_plans(plans)?;
        if screen.heads.is_empty() {
            bail!("no screen could be set up");
        }
        Ok((screen, notifier))
    }

    /// Describes a picture's main screen to apps.
    pub fn output(&self, main: &str) -> Output {
        let infos = plugged_in(&self.device).unwrap_or_default();
        let info = infos.iter().find(|i| name_of(i) == main);
        let (w, h) = info.and_then(connector::Info::size).unwrap_or((0, 0));
        let output = Output::new(
            main.to_owned(),
            PhysicalProperties {
                size: (w as i32, h as i32).into(),
                subpixel: Subpixel::Unknown,
                make: "Unknown".into(),
                model: "Unknown".into(),
                serial_number: "Unknown".into(),
            },
        );
        output.change_current_state(
            Some(self.mode(main)),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Fractional(self.scale(main))),
            None,
        );
        output
    }

    /// The screens that are plugged in now.
    pub fn found(&self) -> Result<Vec<Found>> {
        Ok(plugged_in(&self.device)?
            .iter()
            .map(|info| describe(&self.device, info))
            .collect())
    }

    /// The main screen of every picture that is on at least one screen.
    pub fn pictures(&self) -> Vec<String> {
        let mains = self.shown.iter().map(|s| s.plan.main.clone());
        mains
            .filter(|main| self.heads.iter().any(|h| h.main == *main))
            .collect()
    }

    /// Change what is shown where. Returns false if that is how it already is.
    pub fn use_plans(&mut self, plans: Vec<Plan>) -> Result<bool> {
        let on = |w: &Wanted| self.heads.iter().any(|h| h.name == w.name);
        let same = plans.iter().eq(self.shown.iter().map(|s| &s.plan));
        if !self.active || (same && plans.iter().flat_map(|p| &p.screens).all(on)) {
            return Ok(false);
        }
        let mut old = std::mem::take(&mut self.shown);
        for plan in plans {
            let known = old.iter().position(|s| s.plan.main == plan.main);
            let scene = match known {
                Some(at) => old.swap_remove(at).scene,
                None => {
                    let mut scene = SceneBuilder::new(&mut self.renderer)
                        .context("a shader did not compile")?;
                    scene.effects = self.effects.clone();
                    scene
                }
            };
            self.shown.push(Shown::<R> { plan, scene });
        }
        let infos = plugged_in(&self.device)?;
        self.arrange(&infos);
        Ok(true)
    }

    /// No screen is plugged in any more.
    pub fn unplug_all(&mut self) {
        self.heads.clear();
    }

    /// Make the heads match the plans. One screen failing leaves the others.
    fn arrange(&mut self, infos: &[connector::Info]) {
        let plans: Vec<Plan> = self.shown.iter().map(|s| s.plan.clone()).collect();
        let named = |name: &str| infos.iter().find(|i| name_of(i) == name);
        let wanted = |h: &Head<R>| {
            let mut all = plans.iter().flat_map(|p| &p.screens);
            all.any(|w| w.name == h.name) && named(&h.name).is_some()
        };
        self.heads.retain(wanted);
        for plan in &plans {
            for wanted in &plan.screens {
                let Some(info) = named(&wanted.name) else {
                    continue;
                };
                if let Err(error) = self.set_up(info, wanted, plan) {
                    warn!("{} cannot be used: {error:#}", wanted.name);
                    self.heads.retain(|h| h.name != wanted.name);
                }
            }
        }
        // The one a picture belongs to is drawn, and timed, first.
        self.heads.sort_by_key(|h| h.name != h.main);
        self.apply_tints();
    }

    fn plan(&self, main: &str) -> Option<&Plan> {
        let plans = self.shown.iter().map(|s| &s.plan);
        plans.into_iter().find(|p| p.main == main)
    }

    fn set_up(&mut self, info: &connector::Info, wanted: &Wanted, plan: &Plan) -> Result<()> {
        let mode = mode_for(info, wanted).context("it does not support the size")?;
        let (w, h) = mode.size();
        let hdr_display = hdr_of(&self.device, info);
        let fits = mode.size() == plan.picture && wanted.turn == Transform::Normal;
        let hdr = wanted.hdr && hdr_display.is_some() && fits;
        let source = OutputModeSource::Static {
            size: (i32::from(w), i32::from(h)).into(),
            scale: Scale::from(plan.scale),
            transform: Transform::Normal,
        };
        let placed = if mode.size() == plan.picture && wanted.turn == Transform::Normal {
            None
        } else {
            Some(self.place(plan, wanted.turn)?)
        };
        if let Some(head) = self.heads.iter_mut().find(|h| h.name == wanted.name) {
            head.hdr_display = hdr_display;
            if head.hdr_capable && head.hdr != hdr {
                match set_hdr_props(
                    &self.device,
                    info.handle(),
                    hdr_display.unwrap_or_default(),
                    hdr,
                ) {
                    Ok(()) => head.hdr = hdr,
                    Err(error) => warn!("{}: HDR: {error:#}", wanted.name),
                }
                head.compositor.reset_buffers();
                head.stale = true;
            }
            if head.hdr_target.is_some() && !head.hdr {
                head.hdr_target = None;
            }
            if head.mode != mode {
                head.compositor
                    .use_mode(mode)
                    .map_err(|e| anyhow!("could not change its mode: {e}"))?;
                head.mode = mode;
            }
            head.compositor.set_output_mode_source(source);
            head.compositor.reset_buffers();
            head.placed = placed;
            head.main.clone_from(&plan.main);
            head.vary = wanted.vary;
            head.stale = true;
        } else {
            let crtc = self.free_crtc(info)?;
            let compositor = self.compositor(info, crtc, mode, source, hdr_display.is_some())?;
            let capable = matches!(
                compositor.format(),
                Fourcc::Abgr2101010 | Fourcc::Xbgr2101010
            );
            let mut head = Head::<R> {
                name: wanted.name.clone(),
                main: plan.main.clone(),
                mode,
                compositor,
                pending: false,
                connector: info.handle(),
                vary: wanted.vary,
                hdr_display,
                hdr_capable: capable,
                hdr: false,
                hdr_target: None,
                stale: true,
                placed,
            };
            if capable {
                match set_hdr_props(
                    &self.device,
                    info.handle(),
                    hdr_display.unwrap_or_default(),
                    hdr,
                ) {
                    Ok(()) => head.hdr = hdr,
                    Err(error) => warn!("{}: HDR: {error:#}", wanted.name),
                }
            } else if hdr {
                warn!("{}: its buffers do not support HDR", wanted.name);
            }
            self.heads.push(head);
        }
        if let Some(head) = self.heads.iter_mut().find(|h| h.name == wanted.name) {
            head.use_vary(false);
        }
        info!("using {} at {w}x{h}, {:.2} Hz", wanted.name, rate_of(&mode));
        Ok(())
    }

    fn place(&mut self, plan: &Plan, turn: Transform) -> Result<Placed<R>> {
        let (w, h) = plan.picture;
        let (w, h) = (i32::from(w), i32::from(h));
        Ok(Placed::<R> {
            texture: self.renderer.canvas(Fourcc::Abgr8888, (w, h).into())?,
            damage: OutputDamageTracker::new((w, h), plan.scale, Transform::Normal),
            turn,
            id: Id::new(),
            commit: CommitCounter::default(),
        })
    }

    /// Something to drive a screen with that no other screen is using.
    fn free_crtc(&self, info: &connector::Info) -> Result<crtc::Handle> {
        let all = self.device.resource_handles()?;
        let encoder = |e| self.device.get_encoder(e).ok();
        let now = info.current_encoder().and_then(|e| encoder(e)?.crtc());
        let possible = info
            .encoders()
            .iter()
            .filter_map(|e| encoder(*e))
            .flat_map(|e| all.filter_crtcs(e.possible_crtcs()));
        let used = |c: &crtc::Handle| self.heads.iter().any(|h| h.compositor.crtc() == *c);
        now.into_iter()
            .chain(possible)
            .find(|c| !used(c))
            .context("the graphics card cannot drive any more screens")
    }

    fn compositor(
        &mut self,
        info: &connector::Info,
        crtc: crtc::Handle,
        mode: DrmMode,
        source: OutputModeSource,
        maybe_hdr: bool,
    ) -> Result<Compositor> {
        let surface = self.device.create_surface(crtc, mode, &[info.handle()])?;
        // Overlay planes save little here, and some drivers get them wrong.
        let mut planes = self.device.planes(&crtc)?;
        planes.overlay.clear();
        let formats = Bind::<Dmabuf>::supported_formats(&self.renderer).unwrap_or_default();
        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
        Compositor::new(
            source,
            surface,
            Some(planes),
            GbmAllocator::new(self.gbm.clone(), flags),
            GbmFramebufferExporter::new(self.gbm.clone(), self.node.into()),
            {
                let mut formats = vec![
                    Fourcc::Xrgb8888,
                    Fourcc::Xbgr8888,
                    Fourcc::Argb8888,
                    Fourcc::Abgr8888,
                ];
                if maybe_hdr {
                    formats.insert(0, Fourcc::Xbgr2101010);
                    formats.insert(0, Fourcc::Abgr2101010);
                }
                formats
            },
            formats,
            self.device.cursor_size(),
            Some(self.gbm.clone()),
        )
        .map_err(|e| anyhow!("could not set up the screen: {e}"))
    }

    /// The size of a picture, and how often its main screen shows a new one.
    pub fn mode(&self, main: &str) -> Mode {
        let (w, h) = self.plan(main).map_or((1, 1), |p| p.picture);
        Mode {
            size: (i32::from(w), i32::from(h)).into(),
            refresh: self
                .heads
                .iter()
                .find(|h| h.main == main)
                .map_or(60_000, |h| Mode::from(h.mode).refresh),
        }
    }

    pub fn scale(&self, main: &str) -> f64 {
        self.plan(main).map_or(1.0, |p| p.scale)
    }

    /// Whether the named screen is showing HDR10 now.
    pub fn hdr_on(&self, name: &str) -> bool {
        self.heads.iter().any(|h| h.name == name && h.hdr)
    }

    /// Whether any screen is showing HDR10 now.
    pub fn any_hdr(&self) -> bool {
        self.heads.iter().any(|h| h.hdr)
    }

    /// The HDR limits of a named screen, if it shows HDR now.
    pub fn hdr_display_of(&self, name: &str) -> Option<HdrDisplay> {
        self.heads
            .iter()
            .find(|h| h.name == name && h.hdr)
            .and_then(|h| h.hdr_display)
    }

    /// The HDR limits of the first screen showing HDR, if any.
    pub fn hdr_display(&self) -> Option<HdrDisplay> {
        self.heads
            .iter()
            .find(|h| h.hdr)
            .and_then(|h| h.hdr_display)
    }

    /// Whether a frame of a picture can be drawn now, on any screen. If not,
    /// [`Self::presented`] or [`Self::resume`] will come first.
    pub fn ready(&self, main: &str) -> bool {
        let free = |h: &Head<R>| h.main == main && !h.pending;
        self.active && !self.dark && self.heads.iter().any(free)
    }

    /// A frame is on its way, so another will be asked for.
    pub fn busy(&self) -> bool {
        self.active && self.heads.iter().any(|h| h.pending)
    }

    /// A screen still shows an older picture than others that mirror it.
    pub fn behind(&self, main: &str) -> bool {
        let late = |h: &Head<R>| h.main == main && h.stale;
        self.active && !self.dark && self.heads.iter().any(late)
    }

    /// The last frame is on the screen. Says which picture it was.
    pub fn presented(&mut self, crtc: crtc::Handle) -> Option<String> {
        let mut heads = self.heads.iter_mut();
        let head = heads.find(|h| h.compositor.crtc() == crtc)?;
        head.presented();
        Some(head.main.clone())
    }

    /// What a screen shows now: its size and rate, and the picture's screen.
    pub fn now(&self, name: &str) -> Option<(PixelSize, f64, &str)> {
        let head = self.heads.iter().find(|h| h.name == name)?;
        Some((head.mode.size(), rate_of(&head.mode), &head.main))
    }

    /// Where a touch is in the picture, as apps count it, and the picture's
    /// screen. `at` gives the place on a screen of some size. Without the name
    /// of the screen that was touched, it is taken to be the built-in one.
    pub fn touched(
        &self,
        name: Option<&str>,
        at: impl Fn(PixelSize) -> (f64, f64),
    ) -> Option<(&str, (f64, f64))> {
        let built_in = |h: &&Head<R>| ["eDP", "LVDS", "DSI"].iter().any(|p| h.name.starts_with(p));
        let named = self.heads.iter().find(|h| Some(h.name.as_str()) == name);
        let head = named
            .or_else(|| self.heads.iter().find(built_in))
            .or_else(|| self.heads.first())?;
        let size = head.mode.size();
        let mut at = at(size);
        if let Some(placed) = &head.placed {
            let picture = placed.texture.size();
            at = in_picture(at, size, (picture.w, picture.h), placed.turn);
        }
        let scale = self.scale(&head.main);
        Some((&head.main, (at.0 / scale, at.1 / scale)))
    }

    /// Turn the screens themselves off. The next frame turns them on again.
    pub fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
        for head in &mut self.heads {
            if dark && self.active {
                if let Err(error) = head.compositor.clear() {
                    warn!("{} did not turn off: {error}", head.name);
                }
                head.pending = false;
            }
            head.compositor.reset_buffers();
            head.stale = true;
        }
    }

    /// Another console has the screen now.
    pub fn pause(&mut self) {
        self.active = false;
        self.device.pause();
    }

    pub fn resume(&mut self) -> Result<()> {
        self.device.activate(false)?;
        for head in &mut self.heads {
            if head.pending {
                // Its answer went missing with the screen.
                head.presented();
            }
            head.compositor.reset_state()?;
            head.stale = true;
        }
        self.active = true;
        self.apply_tints();
        Ok(())
    }

    /// Whether an app fills the screen, which some settings depend on.
    pub fn set_full(&mut self, main: &str, full: bool) {
        for head in self.heads.iter_mut().filter(|h| h.main == main) {
            head.use_vary(full);
        }
    }

    /// Whether a screen waits for pictures now.
    pub fn varies(&self, name: &str) -> bool {
        let mut heads = self.heads.iter();
        heads.any(|h| h.name == name && h.compositor.vrr_enabled())
    }

    /// Change the colours of the pictures named, and no others.
    pub fn set_tints(&mut self, tints: HashMap<String, Matrix>) {
        self.tints = tints;
        self.tints.retain(|_, m| *m != tint::PLAIN);
        self.apply_tints();
    }

    fn apply_tints(&mut self) {
        if !self.active {
            return;
        }
        let mut drawn = std::mem::take(&mut self.drawn_tints);
        for head in &self.heads {
            let matrix = self.tints.get(&head.main);
            let Err(error) = tint::set(&self.device, head.compositor.crtc(), matrix) else {
                continue;
            };
            let Some(matrix) = matrix else {
                continue;
            };
            if !self.drawn_tints.contains_key(&head.main) {
                let old = drawn.remove(&head.main);
                if old.is_none() {
                    info!("{}: its colours are changed by drawing: {error}", head.main);
                }
                let tint = Tint::new(old, matrix);
                self.drawn_tints.insert(head.main.clone(), tint);
            }
        }
    }

    pub fn set_effects(&mut self, effects: Effects) {
        if self.effects != effects {
            self.effects = effects.clone();
            for shown in &mut self.shown {
                shown.scene.effects = effects.clone();
            }
            for head in &mut self.heads {
                head.compositor.reset_buffers();
            }
        }
    }

    pub(crate) fn scenes(&mut self) -> impl Iterator<Item = (&str, &mut SceneBuilder<R>)> {
        let shown = self.shown.iter_mut();
        shown.map(|s| (s.plan.main.as_str(), &mut s.scene))
    }

    pub(crate) fn workshop(&mut self, main: &str) -> Option<(&mut R, &mut SceneBuilder<R>)> {
        let shown = self.shown.iter_mut().find(|s| s.plan.main == main)?;
        Some((&mut self.renderer, &mut shown.scene))
    }

    pub(crate) fn work<T>(&mut self, main: &str, job: impl Job<T>) -> Option<T> {
        let (renderer, scene) = self.workshop(main)?;
        Some(job.run(renderer, scene))
    }

    pub(crate) fn blurs(&mut self) -> u64 {
        self.scenes().map(|(_, scene)| scene.blurs()).sum()
    }

    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        let timer = self.timer.as_mut()?;
        self.renderer.timer_take(timer)
    }

    pub fn shm_formats(&self) -> Vec<wl_shm::Format> {
        self.renderer.shm_formats().collect()
    }

    pub fn dmabuf_formats(&self) -> (FormatSet, Option<u64>) {
        (
            self.renderer.dmabuf_formats(),
            self.node.map(|n| n.dev_id()),
        )
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }

    pub fn draw(
        &mut self,
        main: &str,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        if !self.ready(main) {
            return Ok(false);
        }
        let size = self.mode(main).size;
        if let Some(picture) = picture {
            *picture = Some(self.photograph(main, items, scale, size)?);
        }
        let mut shown = self.shown.iter_mut();
        let Some(shown) = shown.find(|s| s.plan.main == main) else {
            return Ok(false);
        };
        let hdr = self.heads.iter().any(|h| h.main == main && h.hdr);
        if hdr && self.final_program.is_none() {
            self.final_program = Some(self.renderer.final_shader()?);
        }
        let at = timing::now();
        let mut elements = shown
            .scene
            .build(&mut self.renderer, items, scale, size, ROWS, hdr);
        timing::done("dmabuf", at);
        if let Some(tint) = self.drawn_tints.get(main) {
            // Under the pointer, which the graphics chip adds by itself.
            let pointer = |e: &Drawable<R>| matches!(e, Drawable::Pointer(_));
            let at = elements.iter().take_while(|e| pointer(e)).count();
            elements.insert(at, Drawable::Tint(tint.over(size)));
        }
        let (mut any, mut failed) = (false, None);
        let clear = self.effects.clear;
        for (index, head) in self.heads.iter_mut().enumerate() {
            if head.main != main {
                continue;
            }
            if head.pending {
                head.stale = true;
                continue;
            }
            let timer = self.timer.as_mut().filter(|_| index == 0);
            let program = self.final_program.as_ref();
            match head.draw(&mut self.renderer, &elements, timer, clear, scale, program) {
                Ok(changed) => any |= changed,
                Err(error) => failed = Some(error.context(head.name.clone())),
            }
        }
        failed.map_or(Ok(any), Err)
    }

    /// Draw everything but the pointer to one side, and read it back: rows
    /// from the top, blue first.
    fn photograph(
        &mut self,
        main: &str,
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
        let mut shown = self.shown.iter_mut();
        let shown = shown
            .find(|s| s.plan.main == main)
            .context("that screen is gone")?;
        let clear = shown.scene.effects.clear;
        let detailed = renderer.reports_draw_phases();
        let at = timing::now();
        let elements = shown
            .scene
            .build(renderer, &items, scale, size, ROWS, false);
        timing::done("dmabuf", at);
        let area = (size.w, size.h).into();
        let mut texture: R::TextureId = renderer.canvas(Fourcc::Abgr8888, area)?;
        let mut target = renderer.onto(&mut texture)?;
        let at = (!detailed).then(timing::now).flatten();
        OutputDamageTracker::new(size, scale, Transform::Normal)
            .render_output(renderer, &mut target, 0, &elements, clear)
            .map_err(|e| anyhow!("drawing failed: {e}"))?;
        timing::done("encode", at);
        let region = Rectangle::from_size(area);
        let at = timing::now();
        let read = renderer.pixels(&target, region);
        timing::done("read", at);
        Ok(read?)
    }
}

/// The next desktop starts with plain colours.
impl<R: Gfx> Drop for ScreenOf<R> {
    fn drop(&mut self) {
        if !self.tints.is_empty() {
            self.set_tints(HashMap::new());
        }
    }
}

impl<R: Gfx> Head<R> {
    fn use_vary(&mut self, full: bool) {
        let wanted = match self.vary {
            Vary::Never => false,
            Vary::Fullscreen => full,
            Vary::Always => true,
        };
        if self.compositor.vrr_enabled() == wanted {
            return;
        }
        let can = matches!(
            self.compositor.vrr_supported(self.connector),
            Ok(VrrSupport::Supported | VrrSupport::RequiresModeset)
        );
        let changed = !wanted || can;
        if !changed {
            info!("{} has no variable refresh rate", self.name);
            self.vary = Vary::Never;
        } else if let Err(error) = self.compositor.use_vrr(wanted) {
            warn!("{}: variable refresh rate: {error}", self.name);
            self.vary = Vary::Never;
        }
    }

    fn presented(&mut self) {
        self.pending = false;
        if let Err(error) = self.compositor.frame_submitted() {
            warn!("a frame was lost: {error}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        renderer: &mut R,
        elements: &[Drawable<R>],
        mut timer: Option<&mut R::Timer>,
        clear: [f32; 4],
        scale: f64,
        final_program: Option<&R::Final>,
    ) -> Result<bool> {
        let detailed = renderer.reports_draw_phases();
        let (w, h) = self.mode.size();
        let (wi, hi) = (i32::from(w), i32::from(h));
        let hdr = self.hdr && self.placed.is_none();
        let hdr_out;
        let middle;
        let (drawn, left_out): (&[Drawable<R>], Color32F) = if hdr {
            let program = final_program.context("no HDR shader")?;
            if self.hdr_target.is_none() {
                self.hdr_target = Some(HdrTarget::<R> {
                    texture: renderer.canvas(Fourcc::Abgr16161616f, (wi, hi).into())?,
                    damage: OutputDamageTracker::new(
                        (wi, hi),
                        Scale::from(scale),
                        Transform::Normal,
                    ),
                    id: Id::new(),
                    commit: CommitCounter::default(),
                });
            }
            let target = self.hdr_target.as_mut().expect("just made");
            if let Some(timer) = &mut timer {
                renderer.timer_begin(timer)?;
            }
            let changed = {
                let mut bound = renderer.onto(&mut target.texture)?;
                let age = if self.stale {
                    0
                } else {
                    usize::from(target.commit != CommitCounter::default())
                };
                let at = (!detailed).then(timing::now).flatten();
                let drawn = target
                    .damage
                    .render_output(renderer, &mut bound, age, elements, clear_to_hdr(clear))
                    .map_err(|e| anyhow!("drawing failed: {e}"))?;
                timing::done("encode", at);
                drawn.damage.is_some()
            };
            if changed || self.stale || target.commit == CommitCounter::default() {
                target.commit.increment();
            }
            hdr_out = [Drawable::Final(Final {
                id: target.id.clone(),
                commit: target.commit,
                texture: target.texture.clone(),
                area: Rectangle::from_size((wi, hi).into()),
                program: program.clone(),
                rows: ROWS,
            })];
            (&hdr_out[..], Color32F::BLACK)
        } else {
            middle = match &mut self.placed {
                Some(placed) => {
                    let at = (!detailed).then(timing::now).flatten();
                    let drawn = placed.draw(renderer, elements, (wi, hi), clear)?;
                    timing::done("encode", at);
                    vec![drawn]
                }
                None => Vec::new(),
            };
            if let Some(timer) = &mut timer {
                renderer.timer_begin(timer)?;
            }
            if self.placed.is_some() {
                (&middle[..], Color32F::BLACK)
            } else {
                (elements, clear.into())
            }
        };
        // An app that fills the screen can be shown without drawing it again.
        let flags =
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
        let changed = {
            let at = (!detailed).then(timing::now).flatten();
            let frame = self
                .compositor
                .render_frame(renderer, drawn, left_out, flags)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            timing::done("encode", at);
            if frame.needs_sync()
                && let PrimaryPlaneElement::Swapchain(element) = &frame.primary_element
            {
                let at = timing::now();
                let _ = element.sync.wait();
                timing::done("render_wait", at);
            }
            !frame.is_empty
        };
        if let Some(timer) = &mut timer {
            renderer.timer_end(timer, changed)?;
        }
        if changed {
            let at = timing::now();
            let queued = self.compositor.queue_frame(());
            timing::done("kms_commit", at);
            queued.map_err(|e| anyhow!("could not show the frame: {e}"))?;
            self.pending = true;
        }
        self.stale = false;
        Ok(changed)
    }
}

/// Undoes what [`Placed::draw`] does to a point.
fn in_picture(
    (x, y): (f64, f64),
    (w, h): PixelSize,
    picture: (i32, i32),
    turn: Transform,
) -> (f64, f64) {
    let shown = turn.transform_size(Size::<i32, Physical>::from(picture));
    let left = f64::from((i32::from(w) - shown.w) / 2);
    let top = f64::from((i32::from(h) - shown.h) / 2);
    let at = Point::<f64, Physical>::from((x - left, y - top));
    let at = turn.transform_point_in(at, &shown.to_f64());
    let within = |v: f64, most: i32| v.clamp(0.0, f64::from(most) - 1.0);
    (within(at.x, picture.0), within(at.y, picture.1))
}

impl<R: Gfx> Placed<R> {
    /// Draw the picture to one side, to go in the middle of a larger screen.
    fn draw(
        &mut self,
        renderer: &mut R,
        elements: &[Drawable<R>],
        (w, h): (i32, i32),
        clear: [f32; 4],
    ) -> Result<Drawable<R>> {
        let changed = {
            let mut target = renderer.onto(&mut self.texture)?;
            let age = usize::from(self.commit != CommitCounter::default());
            self.damage
                .render_output(renderer, &mut target, age, elements, clear)
                .map_err(|e| anyhow!("drawing failed: {e}"))?
                .damage
                .is_some()
        };
        if changed {
            self.commit.increment();
        }
        let size = self.texture.size();
        let shown = self.turn.transform_size(Size::from((size.w, size.h)));
        Ok(Drawable::Picture(Picture {
            id: self.id.clone(),
            commit: self.commit,
            src: Rectangle::from_size(size.to_f64()),
            texture: self.texture.clone(),
            area: Rectangle::new(((w - shown.w) / 2, (h - shown.h) / 2).into(), shown),
            // The setting says how the screen is turned, so the picture goes
            // the other way.
            transform: self.turn.invert(),
            alpha: 1.0,
            fx: None,
        }))
    }
}

/// A real screen drawn with OpenGL ES or Vulkan.
#[allow(private_interfaces)]
pub enum Screen {
    Gles(Box<ScreenOf<GlesRenderer>>),
    Vulkan(Box<ScreenOf<Vulkan>>),
}

macro_rules! on_screen {
    ($self:expr, $screen:ident => $body:expr) => {
        match $self {
            Screen::Gles($screen) => $body,
            Screen::Vulkan($screen) => $body,
        }
    };
}

impl Screen {
    pub fn open(
        fd: OwnedFd,
        plans: impl FnOnce(&[Found]) -> Vec<Plan>,
    ) -> Result<(Self, DrmDeviceNotifier)> {
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let infos = plugged_in(&fd)?;
        let plans = plans(
            &infos
                .iter()
                .map(|info| describe(&fd, info))
                .collect::<Vec<_>>(),
        );
        if std::env::var("KNEAD_RENDERER")
            .map(|value| value == "vulkan")
            .unwrap_or(false)
        {
            match ScreenOf::<Vulkan>::open_with_plans(fd.clone(), plans.clone()) {
                Ok((screen, notifier)) => {
                    return Ok((Screen::Vulkan(Box::new(screen)), notifier));
                }
                Err(error) => warn!("Vulkan screen failed, using OpenGL ES: {error:#}"),
            }
        }
        let (screen, notifier) = ScreenOf::<GlesRenderer>::open_with_plans(fd, plans)?;
        Ok((Screen::Gles(Box::new(screen)), notifier))
    }

    pub fn output(&self, main: &str) -> Output {
        on_screen!(self, screen => screen.output(main))
    }

    pub fn found(&self) -> Result<Vec<Found>> {
        on_screen!(self, screen => screen.found())
    }

    pub fn pictures(&self) -> Vec<String> {
        on_screen!(self, screen => screen.pictures())
    }

    pub fn use_plans(&mut self, plans: Vec<Plan>) -> Result<bool> {
        on_screen!(self, screen => screen.use_plans(plans))
    }

    pub fn unplug_all(&mut self) {
        on_screen!(self, screen => screen.unplug_all())
    }

    pub fn mode(&self, main: &str) -> Mode {
        on_screen!(self, screen => screen.mode(main))
    }

    pub fn scale(&self, main: &str) -> f64 {
        on_screen!(self, screen => screen.scale(main))
    }

    pub fn hdr_on(&self, name: &str) -> bool {
        on_screen!(self, screen => screen.hdr_on(name))
    }

    pub fn any_hdr(&self) -> bool {
        on_screen!(self, screen => screen.any_hdr())
    }

    pub fn hdr_display_of(&self, name: &str) -> Option<HdrDisplay> {
        on_screen!(self, screen => screen.hdr_display_of(name))
    }

    pub fn hdr_display(&self) -> Option<HdrDisplay> {
        on_screen!(self, screen => screen.hdr_display())
    }

    pub fn ready(&self, main: &str) -> bool {
        on_screen!(self, screen => screen.ready(main))
    }

    pub fn busy(&self) -> bool {
        on_screen!(self, screen => screen.busy())
    }

    pub fn behind(&self, main: &str) -> bool {
        on_screen!(self, screen => screen.behind(main))
    }

    pub fn presented(&mut self, crtc: crtc::Handle) -> Option<String> {
        on_screen!(self, screen => screen.presented(crtc))
    }

    pub fn now(&self, name: &str) -> Option<(PixelSize, f64, &str)> {
        on_screen!(self, screen => screen.now(name))
    }

    pub fn touched(
        &self,
        name: Option<&str>,
        at: impl Fn(PixelSize) -> (f64, f64),
    ) -> Option<(&str, (f64, f64))> {
        on_screen!(self, screen => screen.touched(name, at))
    }

    pub fn set_dark(&mut self, dark: bool) {
        on_screen!(self, screen => screen.set_dark(dark))
    }

    pub fn pause(&mut self) {
        on_screen!(self, screen => screen.pause())
    }

    pub fn resume(&mut self) -> Result<()> {
        on_screen!(self, screen => screen.resume())
    }

    pub fn set_full(&mut self, main: &str, full: bool) {
        on_screen!(self, screen => screen.set_full(main, full))
    }

    pub fn varies(&self, name: &str) -> bool {
        on_screen!(self, screen => screen.varies(name))
    }

    pub fn set_tints(&mut self, tints: HashMap<String, Matrix>) {
        on_screen!(self, screen => screen.set_tints(tints))
    }

    pub fn set_effects(&mut self, effects: Effects) {
        on_screen!(self, screen => screen.set_effects(effects))
    }

    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        on_screen!(self, screen => screen.take_gpu_times())
    }

    pub fn shm_formats(&self) -> Vec<wl_shm::Format> {
        on_screen!(self, screen => screen.shm_formats())
    }

    pub fn dmabuf_formats(&mut self) -> (FormatSet, Option<u64>) {
        on_screen!(self, screen => screen.dmabuf_formats())
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        on_screen!(self, screen => screen.import_dmabuf(buffer))
    }

    pub fn draw(
        &mut self,
        main: &str,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        on_screen!(self, screen => screen.draw(main, items, scale, picture))
    }

    pub(crate) fn work<T>(&mut self, main: &str, job: impl Job<T>) -> Option<T> {
        on_screen!(self, screen => screen.work(main, job))
    }

    pub(crate) fn blurs(&mut self) -> u64 {
        on_screen!(self, screen => screen.blurs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touches_follow_a_turned_picture() {
        let at = |turn, picture| in_picture((480.0, 300.0), (1920, 1200), picture, turn);
        assert_eq!(at(Transform::_90, (1200, 1920)), (900.0, 480.0));
        assert_eq!(at(Transform::_180, (1920, 1200)), (1440.0, 900.0));
        assert_eq!(at(Transform::_270, (1200, 1920)), (300.0, 1440.0));
        // With bars above and below.
        assert_eq!(at(Transform::Normal, (1920, 1080)), (480.0, 240.0));
    }
}
