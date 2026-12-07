//! `wp_color_management_v1` (v1) mapping sRGB, Display-P3, BT.2020 PQ/HLG, and scRGB
//! image descriptions directly to Android `ADataSpace` for `ASurfaceTransaction_setBufferDataSpace`.

use std::sync::Mutex;

use smithay::wayland::compositor::{Cacheable, with_states};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{
        self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
    },
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use wayland_server::{
    Client, DataInit, DisplayHandle, New, Resource, Weak, backend::ClientId,
    protocol::wl_surface::WlSurface,
};

use crate::bridge::{
    ADATASPACE_BT2020_HLG, ADATASPACE_BT2020_PQ, ADATASPACE_DISPLAY_P3, ADATASPACE_SCRGB_LINEAR,
    ADATASPACE_SRGB, HdrColorXy, HdrStaticMetadata,
};

use super::color_params::{ColorCreatorIccUserData, ColorCreatorParamsUserData};
use super::state::CompositorState;

/// Double-buffered color management state stored in Smithay's `MultiCache`.
#[derive(Clone, Copy, Debug)]
pub struct ColorSurfaceCachedState {
    pub dataspace: i32,
    pub hdr_metadata: HdrStaticMetadata,
}

impl Default for ColorSurfaceCachedState {
    fn default() -> Self {
        Self {
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
        }
    }
}

impl Cacheable for ColorSurfaceCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

struct ColorSurfaceMarker(Mutex<bool>);

pub struct ColorManagerGlobalData;

pub struct ColorOutputUserData;

pub struct ColorSurfaceFeedbackUserData;

pub struct ImageDescInfoUserData;

pub struct ColorSurfaceUserData {
    surface: Option<Weak<WlSurface>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageDescriptionData {
    pub ready: bool,
    pub primaries: Primaries,
    pub tf: TransferFunction,
    pub dataspace: i32,
    pub hdr_metadata: HdrStaticMetadata,
}

impl ImageDescriptionData {
    pub fn srgb() -> Self {
        Self {
            ready: true,
            primaries: Primaries::Srgb,
            tf: TransferFunction::Srgb,
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
        }
    }

    pub fn scrgb_linear() -> Self {
        Self {
            ready: true,
            primaries: Primaries::Srgb,
            tf: TransferFunction::ExtLinear,
            dataspace: ADATASPACE_SCRGB_LINEAR,
            hdr_metadata: HdrStaticMetadata::default(),
        }
    }

    pub fn not_ready() -> Self {
        Self {
            ready: false,
            primaries: Primaries::Srgb,
            tf: TransferFunction::Srgb,
            dataspace: ADATASPACE_SRGB,
            hdr_metadata: HdrStaticMetadata::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ImageDescUserData(pub ImageDescriptionData);

#[derive(Default)]
pub struct ParametricCreatorData {
    pub primaries: Option<Primaries>,
    pub tf: Option<TransferFunction>,
    pub mastering_primaries: Option<[HdrColorXy; 4]>,
    pub mastering_luminance: Option<(f32, f32)>,
    pub max_cll: Option<f32>,
    pub max_fall: Option<f32>,
}

pub fn resolve_android_dataspace(primaries: Primaries, tf: TransferFunction) -> i32 {
    match (primaries, tf) {
        (Primaries::Bt2020, TransferFunction::St2084Pq) => ADATASPACE_BT2020_PQ,
        (Primaries::Bt2020, TransferFunction::Hlg) => ADATASPACE_BT2020_HLG,
        (Primaries::DisplayP3 | Primaries::DciP3, _) => ADATASPACE_DISPLAY_P3,
        (Primaries::Srgb, TransferFunction::ExtLinear) => ADATASPACE_SCRGB_LINEAR,
        _ => ADATASPACE_SRGB,
    }
}

pub(super) fn is_supported_primaries(p: Primaries) -> bool {
    matches!(
        p,
        Primaries::Srgb | Primaries::DisplayP3 | Primaries::DciP3 | Primaries::Bt2020
    )
}

pub(super) fn is_supported_tf(tf: TransferFunction) -> bool {
    matches!(
        tf,
        TransferFunction::Srgb
            | TransferFunction::Gamma22
            | TransferFunction::St2084Pq
            | TransferFunction::Hlg
            | TransferFunction::ExtLinear
    )
}

fn is_supported_intent(intent: RenderIntent) -> bool {
    matches!(intent, RenderIntent::Perceptual | RenderIntent::Relative)
}

pub(super) fn create_ready_desc(
    state: &mut CompositorState,
    new_id: New<WpImageDescriptionV1>,
    data_init: &mut DataInit<'_, CompositorState>,
    desc: ImageDescriptionData,
) {
    let identity = state.alloc_id() as u32;
    let obj = data_init.init(new_id, ImageDescUserData(desc));
    obj.ready(identity);
}

// ---------------------------------------------------------------------------
// Dispatch2: wp_color_manager_v1 (v1)
// ---------------------------------------------------------------------------

impl GlobalDispatch2<WpColorManagerV1, CompositorState> for ColorManagerGlobalData {
    fn bind(
        &self,
        _state: &mut CompositorState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let mgr = data_init.init(resource, ColorManagerGlobalData);
        mgr.supported_intent(RenderIntent::Perceptual);
        mgr.supported_intent(RenderIntent::Relative);
        mgr.supported_feature(Feature::Parametric);
        mgr.supported_feature(Feature::SetMasteringDisplayPrimaries);
        mgr.supported_feature(Feature::WindowsScrgb);
        mgr.supported_primaries_named(Primaries::Srgb);
        mgr.supported_primaries_named(Primaries::DisplayP3);
        mgr.supported_primaries_named(Primaries::DciP3);
        mgr.supported_primaries_named(Primaries::Bt2020);
        mgr.supported_tf_named(TransferFunction::Srgb);
        mgr.supported_tf_named(TransferFunction::Gamma22);
        mgr.supported_tf_named(TransferFunction::St2084Pq);
        mgr.supported_tf_named(TransferFunction::Hlg);
        mgr.supported_tf_named(TransferFunction::ExtLinear);
        mgr.done();
    }
}

impl Dispatch2<WpColorManagerV1, CompositorState> for ColorManagerGlobalData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        resource: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            wp_color_manager_v1::Request::GetOutput { id, .. } => {
                data_init.init(id, ColorOutputUserData);
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                let exists = with_states(&surface, |states| {
                    let marker = states
                        .data_map
                        .get_or_insert_threadsafe(|| ColorSurfaceMarker(Mutex::new(false)));
                    let mut guard = marker.0.lock().unwrap();
                    if *guard {
                        true
                    } else {
                        *guard = true;
                        false
                    }
                });
                if exists {
                    resource.post_error(
                        wp_color_manager_v1::Error::SurfaceExists,
                        "surface already has wp_color_management_surface_v1",
                    );
                    data_init.init(id, ColorSurfaceUserData { surface: None });
                    return;
                }
                data_init.init(
                    id,
                    ColorSurfaceUserData {
                        surface: Some(surface.downgrade()),
                    },
                );
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, .. } => {
                data_init.init(id, ColorSurfaceFeedbackUserData);
            }
            wp_color_manager_v1::Request::CreateIccCreator { obj } => {
                resource.post_error(
                    wp_color_manager_v1::Error::UnsupportedFeature,
                    "ICC profile creators are not supported; use parametric creator",
                );
                data_init.init(obj, ColorCreatorIccUserData);
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                data_init.init(obj, ColorCreatorParamsUserData::new());
            }
            wp_color_manager_v1::Request::CreateWindowsScrgb { image_description } => {
                create_ready_desc(
                    state,
                    image_description,
                    data_init,
                    ImageDescriptionData::scrgb_linear(),
                );
            }
            wp_color_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch2<WpColorManagementOutputV1, CompositorState> for ColorOutputUserData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        _resource: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wp_color_management_output_v1::Request::GetImageDescription { image_description } =
            request
        {
            create_ready_desc(
                state,
                image_description,
                data_init,
                ImageDescriptionData::srgb(),
            );
        }
    }
}

impl Dispatch2<WpColorManagementSurfaceV1, CompositorState> for ColorSurfaceUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let Some(weak_surface) = self.surface.as_ref() else {
            return;
        };
        match request {
            wp_color_management_surface_v1::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Ok(surface) = weak_surface.upgrade() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface was destroyed",
                    );
                    return;
                };
                let Ok(intent) = render_intent.into_result() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::RenderIntent,
                        "invalid render intent",
                    );
                    return;
                };
                if !is_supported_intent(intent) {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::RenderIntent,
                        "unsupported render intent",
                    );
                    return;
                }
                let Some(desc) = image_description
                    .data::<ImageDescUserData>()
                    .map(|d| d.0)
                    .filter(|d| d.ready)
                else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    let mut guard = states.cached_state.get::<ColorSurfaceCachedState>();
                    let pending = guard.pending();
                    pending.dataspace = desc.dataspace;
                    pending.hdr_metadata = desc.hdr_metadata;
                });
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                let Ok(surface) = weak_surface.upgrade() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface was destroyed",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    *states
                        .cached_state
                        .get::<ColorSurfaceCachedState>()
                        .pending() = ColorSurfaceCachedState::default();
                });
            }
            wp_color_management_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        &self,
        _state: &mut CompositorState,
        _client: ClientId,
        _resource: &WpColorManagementSurfaceV1,
    ) {
        let Some(Ok(surface)) = self.surface.as_ref().map(Weak::upgrade) else {
            return;
        };
        with_states(&surface, |states| {
            if let Some(marker) = states.data_map.get::<ColorSurfaceMarker>() {
                *marker.0.lock().unwrap() = false;
            }
            *states
                .cached_state
                .get::<ColorSurfaceCachedState>()
                .pending() = ColorSurfaceCachedState::default();
        });
    }
}

impl Dispatch2<WpColorManagementSurfaceFeedbackV1, CompositorState>
    for ColorSurfaceFeedbackUserData
{
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        _resource: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            wp_color_management_surface_feedback_v1::Request::GetPreferred {
                image_description,
            }
            | wp_color_management_surface_feedback_v1::Request::GetPreferredParametric {
                image_description,
            } => {
                create_ready_desc(
                    state,
                    image_description,
                    data_init,
                    ImageDescriptionData::srgb(),
                );
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpImageDescriptionV1, CompositorState> for ImageDescUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wp_image_description_v1::Request::GetInformation { information } = request {
            let info = data_init.init(information, ImageDescInfoUserData);
            if self.0.ready {
                info.primaries_named(self.0.primaries);
                info.tf_named(self.0.tf);
                info.done();
            } else {
                resource.post_error(
                    wp_image_description_v1::Error::NotReady,
                    "image description is not ready",
                );
            }
        }
    }
}

impl Dispatch2<WpImageDescriptionInfoV1, CompositorState> for ImageDescInfoUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: wp_image_description_info_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
    }
}
