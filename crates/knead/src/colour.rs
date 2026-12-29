//! Colour management: clients say how their pixels count colour, and learn
//! how the output shows it. HDR10 surfaces are drawn as PQ in BT.2020 beside
//! ordinary sRGB windows.

use std::{
    cell::Cell,
    sync::atomic::{AtomicU32, Ordering},
};

use knead_render::{ColourSpace, HdrDisplay};
use smithay::{
    output::Output,
    reexports::wayland_server,
    reexports::wayland_server::{
        Client, DataInit, DisplayHandle, New, Resource, protocol::wl_surface::WlSurface,
    },
    wayland::{Dispatch2, GlobalDispatch2, compositor::with_states},
};

use crate::state::Knead;

use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{self, WpColorManagerV1},
    wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// One image description: what pixel values mean.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageDesc {
    pub primaries: u32,
    pub tf: u32,
    pub min_lum: u32,
    pub max_lum: u32,
    pub ref_lum: u32,
    pub mastering: Option<[i32; 8]>,
    pub mastering_min: u32,
    pub mastering_max: u32,
    pub max_cll: u32,
    pub max_fall: u32,
}

impl ImageDesc {
    pub fn srgb() -> Self {
        Self {
            primaries: wp_color_manager_v1::Primaries::Srgb as u32,
            tf: wp_color_manager_v1::TransferFunction::Srgb as u32,
            min_lum: 2000,
            max_lum: 80,
            ref_lum: 80,
            mastering: None,
            mastering_min: 0,
            mastering_max: 0,
            max_cll: 0,
            max_fall: 0,
        }
    }

    pub fn hdr10(display: Option<HdrDisplay>) -> Self {
        let max = display.map_or(1000.0, |d| d.max_nits).round() as u32;
        Self {
            primaries: wp_color_manager_v1::Primaries::Bt2020 as u32,
            tf: wp_color_manager_v1::TransferFunction::St2084Pq as u32,
            min_lum: 50,
            max_lum: 10_000,
            ref_lum: 203,
            mastering: Some([
                708000, 292000, 170000, 797000, 131000, 46000, 312700, 329000,
            ]),
            mastering_min: 50,
            mastering_max: max,
            max_cll: max,
            max_fall: display.map_or(max, |d| d.fall_nits.round() as u32),
        }
    }

    pub fn space(&self) -> ColourSpace {
        if self.tf == wp_color_manager_v1::TransferFunction::St2084Pq as u32
            && self.primaries == wp_color_manager_v1::Primaries::Bt2020 as u32
        {
            ColourSpace::Hdr10
        } else {
            ColourSpace::Srgb
        }
    }
}

pub struct Global;

/// Add the colour manager to the display, so apps can describe their colours.
pub fn register(display: &DisplayHandle) {
    display.create_global::<Knead, WpColorManagerV1, _>(1, Global);
}

fn identity() -> u32 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1)
}

fn new_desc(
    init: &mut DataInit<'_, Knead>,
    resource: New<WpImageDescriptionV1>,
    desc: ImageDesc,
) -> WpImageDescriptionV1 {
    let id = identity();
    let object = init.init(resource, DescData { desc });
    object.ready(id);
    object
}

fn preferred(state: &Knead) -> ImageDesc {
    if let Some(display) = state.gfx.hdr_display() {
        ImageDesc::hdr10(Some(display))
    } else {
        ImageDesc::srgb()
    }
}

struct ManagerData;
struct OutputData {
    name: String,
}
struct SurfaceData {
    surface: WlSurface,
}
struct FeedbackData;
#[derive(Default)]
struct Params {
    tf_named: Option<u32>,
    tf_power: Option<u32>,
    primaries_named: Option<u32>,
    primaries: Option<[i32; 8]>,
    luminances: Option<(u32, u32, u32)>,
    mastering: Option<[i32; 8]>,
    mastering_lum: Option<(u32, u32)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}
struct ParamData {
    state: std::sync::Mutex<Params>,
}
impl Default for ParamData {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::new(Params::default()),
        }
    }
}
#[derive(Clone, Copy)]
struct DescData {
    desc: ImageDesc,
}
struct InfoData;
struct IccData;

impl GlobalDispatch2<WpColorManagerV1, Knead> for Global {
    fn bind(
        &self,
        _state: &mut Knead,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        init: &mut DataInit<'_, Knead>,
    ) {
        let manager = init.init(resource, ManagerData);
        use wp_color_manager_v1::{Feature, Primaries, RenderIntent, TransferFunction};
        manager.supported_intent(RenderIntent::Perceptual);
        manager.supported_intent(RenderIntent::Relative);
        for feature in [
            Feature::Parametric,
            Feature::SetLuminances,
            Feature::SetMasteringDisplayPrimaries,
        ] {
            manager.supported_feature(feature);
        }
        for tf in [
            TransferFunction::Srgb,
            TransferFunction::Gamma22,
            TransferFunction::Bt1886,
            TransferFunction::St2084Pq,
        ] {
            manager.supported_tf_named(tf);
        }
        for primaries in [Primaries::Srgb, Primaries::Bt2020] {
            manager.supported_primaries_named(primaries);
        }
        manager.done();
    }
}

impl Dispatch2<WpColorManagerV1, Knead> for ManagerData {
    fn request(
        &self,
        state: &mut Knead,
        _client: &Client,
        _manager: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_color_manager_v1::Request;
        let _ = state;
        match request {
            Request::Destroy => {}
            Request::GetOutput { id, output } => {
                let name = Output::from_resource(&output)
                    .map(|o| o.name())
                    .unwrap_or_default();
                let _ = init.init(id, OutputData { name });
            }
            Request::GetSurface { id, surface } => {
                // A second object for the same surface is an error; one is enough.
                let _ = init.init(
                    id,
                    SurfaceData {
                        surface: surface.clone(),
                    },
                );
                with_states(&surface, |states| {
                    states.data_map.insert_if_missing(Pending::default);
                });
            }
            Request::GetSurfaceFeedback { id, surface: _ } => {
                let _ = init.init(id, FeedbackData);
            }
            Request::CreateIccCreator { obj } => {
                let _ = init.init(obj, IccData);
            }
            Request::CreateParametricCreator { obj } => {
                let _ = init.init(obj, ParamData::default());
            }
            Request::CreateWindowsScrgb { image_description } => {
                let object = init.init(
                    image_description,
                    DescData {
                        desc: ImageDesc::srgb(),
                    },
                );
                object.failed(
                    wp_image_description_v1::Cause::Unsupported,
                    "linear sRGB is not supported".into(),
                );
            }
            Request::GetImageDescription {
                image_description,
                reference,
            } => {
                let desc = reference
                    .data::<DescData>()
                    .map(|d| d.desc)
                    .unwrap_or_else(ImageDesc::srgb);
                new_desc(init, image_description, desc);
            }
            Request::CreateWindowsBt2100 { image_description } => {
                new_desc(init, image_description, ImageDesc::hdr10(None));
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpColorManagementOutputV1, Knead> for OutputData {
    fn request(
        &self,
        state: &mut Knead,
        _client: &Client,
        _object: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_color_management_output_v1::Request;
        match request {
            Request::Destroy => {}
            Request::GetImageDescription { image_description } => {
                let desc = if state.gfx.hdr_on(&self.name) {
                    ImageDesc::hdr10(state.gfx.hdr_display_of(&self.name))
                } else {
                    ImageDesc::srgb()
                };
                new_desc(init, image_description, desc);
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpColorManagementSurfaceV1, Knead> for SurfaceData {
    fn request(
        &self,
        _state: &mut Knead,
        _client: &Client,
        _object: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Knead>,
    ) {
        use wp_color_management_surface_v1::Request;
        let pending = |value: Option<ImageDesc>| {
            with_states(&self.surface, |states| {
                if let Some(cell) = states.data_map.get::<Pending>() {
                    cell.0.set(Some(value));
                }
            });
        };
        match request {
            Request::Destroy => {}
            Request::SetImageDescription {
                image_description,
                render_intent: _,
            } => {
                let desc = image_description.data::<DescData>().map(|d| d.desc);
                if let Some(desc) = desc {
                    pending(Some(desc));
                }
            }
            Request::UnsetImageDescription => pending(None),
            _ => {}
        }
    }
}

impl Dispatch2<WpColorManagementSurfaceFeedbackV1, Knead> for FeedbackData {
    fn request(
        &self,
        state: &mut Knead,
        _client: &Client,
        object: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_color_management_surface_feedback_v1::Request;
        match request {
            Request::Destroy => {}
            Request::GetPreferred { image_description } => {
                let desc = preferred(state);
                let id = identity();
                let made = init.init(image_description, DescData { desc });
                made.ready(id);
                if object.version() >= 2 {
                    object.preferred_changed2(0, id);
                } else {
                    object.preferred_changed(id);
                }
            }
            Request::GetPreferredParametric { image_description } => {
                let desc = preferred(state);
                let id = identity();
                let made = init.init(image_description, DescData { desc });
                made.ready(id);
                if object.version() >= 2 {
                    object.preferred_changed2(0, id);
                } else {
                    object.preferred_changed(id);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpImageDescriptionCreatorIccV1, Knead> for IccData {
    fn request(
        &self,
        _state: &mut Knead,
        _client: &Client,
        _object: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_image_description_creator_icc_v1::Request;
        match request {
            Request::SetIccFile { .. } => {}
            Request::Create { image_description } => {
                let object = init.init(
                    image_description,
                    DescData {
                        desc: ImageDesc::srgb(),
                    },
                );
                object.failed(
                    wp_image_description_v1::Cause::Unsupported,
                    "ICC profiles are not supported".into(),
                );
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpImageDescriptionCreatorParamsV1, Knead> for ParamData {
    fn request(
        &self,
        _state: &mut Knead,
        _client: &Client,
        _object: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_image_description_creator_params_v1::Request;
        let mut p = self.state.lock().unwrap();
        match request {
            Request::SetTfNamed { tf } => {
                p.tf_named = Some(match tf {
                    wayland_server::WEnum::Value(value) => value as u32,
                    wayland_server::WEnum::Unknown(value) => value,
                });
            }
            Request::SetTfPower { eexp } => p.tf_power = Some(eexp),
            Request::SetPrimariesNamed { primaries } => {
                p.primaries_named = Some(match primaries {
                    wayland_server::WEnum::Value(value) => value as u32,
                    wayland_server::WEnum::Unknown(value) => value,
                });
            }
            Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => p.primaries = Some([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => p.luminances = Some((min_lum, max_lum, reference_lum)),
            Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => p.mastering = Some([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            Request::SetMasteringLuminance { min_lum, max_lum } => {
                p.mastering_lum = Some((min_lum, max_lum));
            }
            Request::SetMaxCll { max_cll } => p.max_cll = Some(max_cll),
            Request::SetMaxFall { max_fall } => p.max_fall = Some(max_fall),
            Request::Create { image_description } => {
                let default = ImageDesc::srgb();
                let pq = p.tf_named == Some(wp_color_manager_v1::TransferFunction::St2084Pq as u32);
                let (min_lum, max_lum, ref_lum) = p.luminances.unwrap_or(if pq {
                    (50, 10_000, 203)
                } else {
                    (2000, 80, 80)
                });
                let desc = ImageDesc {
                    primaries: p.primaries_named.unwrap_or(default.primaries),
                    tf: p.tf_named.unwrap_or(default.tf),
                    min_lum,
                    max_lum,
                    ref_lum,
                    mastering: p.mastering,
                    mastering_min: p.mastering_lum.map_or(0, |l| l.0),
                    mastering_max: p.mastering_lum.map_or(0, |l| l.1),
                    max_cll: p.max_cll.unwrap_or(0),
                    max_fall: p.max_fall.unwrap_or(0),
                };
                new_desc(init, image_description, desc);
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpImageDescriptionV1, Knead> for DescData {
    fn request(
        &self,
        state: &mut Knead,
        _client: &Client,
        _object: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Knead>,
    ) {
        use wp_image_description_v1::Request;
        match request {
            Request::Destroy => {}
            Request::GetInformation { information } => {
                let info = init.init(information, InfoData);
                use wp_color_manager_v1::{Primaries, TransferFunction};
                info.primaries_named(
                    Primaries::try_from(self.desc.primaries).unwrap_or(Primaries::Srgb),
                );
                info.tf_named(
                    TransferFunction::try_from(self.desc.tf).unwrap_or(TransferFunction::Srgb),
                );
                info.luminances(self.desc.min_lum, self.desc.max_lum, self.desc.ref_lum);
                if let Some(m) = self.desc.mastering {
                    info.target_primaries(m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7]);
                }
                info.target_luminance(self.desc.mastering_min, self.desc.mastering_max);
                if self.desc.max_cll > 0 {
                    info.target_max_cll(self.desc.max_cll);
                }
                if self.desc.max_fall > 0 {
                    info.target_max_fall(self.desc.max_fall);
                }
                // `done` is a destructor event. Sending it here would remove the
                // new info object before wayland-backend attaches its data.
                state.handle.insert_idle(move |_| {
                    info.done();
                });
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpImageDescriptionInfoV1, Knead> for InfoData {
    fn request(
        &self,
        _state: &mut Knead,
        _client: &Client,
        _object: &WpImageDescriptionInfoV1,
        request: wp_image_description_info_v1::Request,
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Knead>,
    ) {
        let _ = request;
    }
}

#[derive(Default)]
struct Pending(Cell<Option<Option<ImageDesc>>>);

/// Apply the colour description a surface set before this commit.
pub fn commit(surface: &WlSurface) {
    let next = with_states(surface, |states| {
        states
            .data_map
            .get::<Pending>()
            .and_then(|pending| pending.0.take())
    });
    let Some(next) = next else {
        return;
    };
    let space = next.map_or(ColourSpace::Srgb, |desc| desc.space());
    with_states(surface, |states| {
        if let Some(cell) = states.data_map.get::<Cell<ColourSpace>>() {
            cell.set(space);
        } else {
            states.data_map.insert_if_missing(|| Cell::new(space));
        }
    });
}
