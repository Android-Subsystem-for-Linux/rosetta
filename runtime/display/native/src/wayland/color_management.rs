//! `wp_color_management_v1` (v1) mapping sRGB, Display-P3, BT.2020 PQ/HLG, and scRGB
//! image descriptions directly to Android `ADataSpace` for `ASurfaceTransaction_setBufferDataSpace`.

use std::collections::HashMap;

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
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use crate::bridge::{
    ADATASPACE_BT2020_HLG, ADATASPACE_BT2020_PQ, ADATASPACE_DISPLAY_P3, ADATASPACE_SCRGB_LINEAR,
    ADATASPACE_SRGB, HdrColorXy, HdrStaticMetadata,
};

use super::state::CompositorState;
use super::surface::{SurfaceId, surface_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorCreatorId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageDescId(pub u64);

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
}

#[derive(Default)]
pub struct ParametricCreatorData {
    pub primaries: Option<Primaries>,
    pub tf: Option<TransferFunction>,
    pub mastering_primaries: Option<[HdrColorXy; 4]>,
    pub mastering_luminance: Option<(f32, f32)>,
    pub max_cll: Option<f32>,
    pub max_fall: Option<f32>,
}

#[derive(Default)]
pub struct ColorManagementState {
    pub color_surfaces: HashMap<ColorSurfaceId, SurfaceId>,
    pub parametric_creators: HashMap<ColorCreatorId, ParametricCreatorData>,
    pub image_descriptions: HashMap<ImageDescId, ImageDescriptionData>,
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
    let id = ImageDescId(state.alloc_id());
    let obj = data_init.init(new_id, id);
    state.color_mgmt.image_descriptions.insert(id, desc);
    obj.ready(id.0 as u32);
}

// ---------------------------------------------------------------------------
// wp_color_manager_v1 (v1)
// ---------------------------------------------------------------------------

impl GlobalDispatch<WpColorManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mgr = data_init.init(resource, ());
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

impl Dispatch<WpColorManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_manager_v1::Request::GetOutput { id, .. } => {
                data_init.init(id, ());
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                let Some(sid) = surface_id(&surface) else {
                    data_init.init(id, ColorSurfaceId(0));
                    return;
                };
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    if s.has_color_surface {
                        resource.post_error(
                            wp_color_manager_v1::Error::SurfaceExists,
                            "surface already has wp_color_management_surface_v1",
                        );
                        data_init.init(id, ColorSurfaceId(0));
                        return;
                    }
                    s.has_color_surface = true;
                }
                let csid = ColorSurfaceId(state.alloc_id());
                data_init.init(id, csid);
                state.color_mgmt.color_surfaces.insert(csid, sid);
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, .. } => {
                data_init.init(id, ());
            }
            wp_color_manager_v1::Request::CreateIccCreator { obj } => {
                resource.post_error(
                    wp_color_manager_v1::Error::UnsupportedFeature,
                    "ICC profile creators are not supported; use parametric creator",
                );
                data_init.init(obj, ());
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                let cid = ColorCreatorId(state.alloc_id());
                data_init.init(obj, cid);
                state
                    .color_mgmt
                    .parametric_creators
                    .insert(cid, ParametricCreatorData::default());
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

impl Dispatch<WpColorManagementOutputV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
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

impl Dispatch<WpColorManagementSurfaceV1, ColorSurfaceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        csid: &ColorSurfaceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_surface_v1::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Some(&sid) = state.color_mgmt.color_surfaces.get(csid) else {
                    return;
                };
                if !state.surfaces.contains_key(&sid) {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface was destroyed",
                    );
                    return;
                }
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
                let Some(desc_id) = image_description.data::<ImageDescId>().copied() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "unknown image description",
                    );
                    return;
                };
                let Some(desc) = state
                    .color_mgmt
                    .image_descriptions
                    .get(&desc_id)
                    .copied()
                    .filter(|d| d.ready)
                else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                };
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending.dataspace = Some(desc.dataspace);
                    s.pending.hdr_metadata = Some(desc.hdr_metadata);
                }
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                if let Some(&sid) = state.color_mgmt.color_surfaces.get(csid) {
                    if let Some(s) = state.surfaces.get_mut(&sid) {
                        s.pending.dataspace = Some(ADATASPACE_SRGB);
                        s.pending.hdr_metadata = Some(HdrStaticMetadata::default());
                    } else {
                        resource.post_error(
                            wp_color_management_surface_v1::Error::Inert,
                            "wl_surface was destroyed",
                        );
                    }
                }
            }
            wp_color_management_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpColorManagementSurfaceV1,
        csid: &ColorSurfaceId,
    ) {
        if let Some(sid) = state.color_mgmt.color_surfaces.remove(csid)
            && let Some(s) = state.surfaces.get_mut(&sid)
        {
            s.has_color_surface = false;
            s.pending.dataspace = Some(ADATASPACE_SRGB);
            s.pending.hdr_metadata = Some(HdrStaticMetadata::default());
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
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

impl Dispatch<WpImageDescriptionV1, ImageDescId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        id: &ImageDescId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_v1::Request::GetInformation { information } = request {
            let info = data_init.init(information, ());
            if let Some(desc) = state.color_mgmt.image_descriptions.get(id).copied()
                && desc.ready
            {
                info.primaries_named(desc.primaries);
                info.tf_named(desc.tf);
                info.done();
            } else {
                resource.post_error(
                    wp_image_description_v1::Error::NotReady,
                    "image description is not ready",
                );
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpImageDescriptionV1,
        id: &ImageDescId,
    ) {
        state.color_mgmt.image_descriptions.remove(id);
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: wp_image_description_info_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
