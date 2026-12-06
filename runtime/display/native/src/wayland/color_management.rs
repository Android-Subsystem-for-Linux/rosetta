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
    wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, Cause, WpImageDescriptionV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use crate::bridge::{
    ADATASPACE_BT2020_HLG, ADATASPACE_BT2020_PQ, ADATASPACE_DISPLAY_P3, ADATASPACE_SCRGB_LINEAR,
    ADATASPACE_SRGB,
};

use super::state::CompositorState;
use super::surface::{SurfaceId, surface_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorCreatorId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageDescId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDescriptionData {
    pub ready: bool,
    pub primaries: Primaries,
    pub tf: TransferFunction,
    pub dataspace: i32,
}

impl ImageDescriptionData {
    pub fn srgb() -> Self {
        Self {
            ready: true,
            primaries: Primaries::Srgb,
            tf: TransferFunction::Srgb,
            dataspace: ADATASPACE_SRGB,
        }
    }

    pub fn scrgb_linear() -> Self {
        Self {
            ready: true,
            primaries: Primaries::Srgb,
            tf: TransferFunction::ExtLinear,
            dataspace: ADATASPACE_SCRGB_LINEAR,
        }
    }
}

#[derive(Default)]
pub struct ParametricCreatorData {
    pub primaries: Option<Primaries>,
    pub tf: Option<TransferFunction>,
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

fn is_supported_primaries(p: Primaries) -> bool {
    matches!(
        p,
        Primaries::Srgb | Primaries::DisplayP3 | Primaries::DciP3 | Primaries::Bt2020
    )
}

fn is_supported_tf(tf: TransferFunction) -> bool {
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

fn create_ready_desc(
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
                }
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                if let Some(&sid) = state.color_mgmt.color_surfaces.get(csid) {
                    if let Some(s) = state.surfaces.get_mut(&sid) {
                        s.pending.dataspace = Some(ADATASPACE_SRGB);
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

impl Dispatch<WpImageDescriptionCreatorIccV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_creator_icc_v1::Request::Create { image_description } = request
        {
            let id = ImageDescId(state.alloc_id());
            let obj = data_init.init(image_description, id);
            obj.failed(Cause::Unsupported, "ICC profiles not supported".into());
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ColorCreatorId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        cid: &ColorCreatorId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_image_description_creator_params_v1::Request::SetTfNamed { tf } => {
                let Some(creator) = state.color_mgmt.parametric_creators.get_mut(cid) else {
                    return;
                };
                if creator.tf.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                let Ok(parsed) = tf.into_result() else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "unknown transfer function",
                    );
                    return;
                };
                if !is_supported_tf(parsed) {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "unsupported transfer function",
                    );
                    return;
                }
                creator.tf = Some(parsed);
            }
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                let Some(creator) = state.color_mgmt.parametric_creators.get_mut(cid) else {
                    return;
                };
                if creator.primaries.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "primaries already set",
                    );
                    return;
                }
                let Ok(parsed) = primaries.into_result() else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                        "unknown primaries",
                    );
                    return;
                };
                if !is_supported_primaries(parsed) {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                        "unsupported primaries",
                    );
                    return;
                }
                creator.primaries = Some(parsed);
            }
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                let Some(creator) = state.color_mgmt.parametric_creators.remove(cid) else {
                    let id = ImageDescId(state.alloc_id());
                    let obj = data_init.init(image_description, id);
                    obj.failed(Cause::Unsupported, "creator already consumed".into());
                    return;
                };
                let primaries = creator.primaries.unwrap_or(Primaries::Srgb);
                let tf = creator.tf.unwrap_or(TransferFunction::Srgb);
                let dataspace = resolve_android_dataspace(primaries, tf);
                create_ready_desc(
                    state,
                    image_description,
                    data_init,
                    ImageDescriptionData {
                        ready: true,
                        primaries,
                        tf,
                        dataspace,
                    },
                );
            }
            wp_image_description_creator_params_v1::Request::SetTfPower { .. }
            | wp_image_description_creator_params_v1::Request::SetPrimaries { .. }
            | wp_image_description_creator_params_v1::Request::SetLuminances { .. }
            | wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                ..
            }
            | wp_image_description_creator_params_v1::Request::SetMasteringLuminance { .. }
            | wp_image_description_creator_params_v1::Request::SetMaxCll { .. }
            | wp_image_description_creator_params_v1::Request::SetMaxFall { .. } => {
                resource.post_error(
                    wp_image_description_creator_params_v1::Error::UnsupportedFeature,
                    "custom parametric feature not advertised",
                );
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WpImageDescriptionCreatorParamsV1,
        cid: &ColorCreatorId,
    ) {
        state.color_mgmt.parametric_creators.remove(cid);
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
