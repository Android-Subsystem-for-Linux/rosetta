//! Parametric and ICC image description creators for `wp_color_management_v1`,
//! converting named primaries/TF and SMPTE ST 2086 / CTA-861.3 static HDR metadata into
//! Android `ADataSpace` + `HdrStaticMetadata`.

use std::sync::Mutex;

use smithay::wayland::Dispatch2;
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_manager_v1::{Primaries, TransferFunction},
    wp_image_description_creator_icc_v1::{self, WpImageDescriptionCreatorIccV1},
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_v1::Cause,
};
use wayland_server::{Client, DataInit, DisplayHandle, Resource};

use crate::bridge::{HdrColorXy, HdrMetadataCta8613, HdrMetadataSmpte2086, HdrStaticMetadata};

use super::color_management::{
    ImageDescUserData, ImageDescriptionData, ParametricCreatorData, create_ready_desc,
    is_supported_primaries, is_supported_tf, resolve_android_dataspace,
};
use super::state::CompositorState;

pub struct ColorCreatorIccUserData;

pub struct ColorCreatorParamsUserData(Mutex<Option<ParametricCreatorData>>);

impl ColorCreatorParamsUserData {
    pub fn new() -> Self {
        Self(Mutex::new(Some(ParametricCreatorData::default())))
    }
}

impl Default for ColorCreatorParamsUserData {
    fn default() -> Self {
        Self::new()
    }
}

fn default_primaries_xy(primaries: Primaries) -> [HdrColorXy; 4] {
    match primaries {
        Primaries::Bt2020 => [
            HdrColorXy { x: 0.708, y: 0.292 },
            HdrColorXy { x: 0.170, y: 0.797 },
            HdrColorXy { x: 0.131, y: 0.046 },
            HdrColorXy {
                x: 0.3127,
                y: 0.3290,
            },
        ],
        Primaries::DisplayP3 | Primaries::DciP3 => [
            HdrColorXy { x: 0.680, y: 0.320 },
            HdrColorXy { x: 0.265, y: 0.690 },
            HdrColorXy { x: 0.150, y: 0.060 },
            HdrColorXy {
                x: 0.3127,
                y: 0.3290,
            },
        ],
        _ => [
            HdrColorXy { x: 0.640, y: 0.330 },
            HdrColorXy { x: 0.300, y: 0.600 },
            HdrColorXy { x: 0.150, y: 0.060 },
            HdrColorXy {
                x: 0.3127,
                y: 0.3290,
            },
        ],
    }
}

fn build_hdr_metadata(creator: &ParametricCreatorData, primaries: Primaries) -> HdrStaticMetadata {
    let smpte2086 =
        if creator.mastering_primaries.is_some() || creator.mastering_luminance.is_some() {
            let [r, g, b, w] = creator
                .mastering_primaries
                .unwrap_or_else(|| default_primaries_xy(primaries));
            let (min_luminance, max_luminance) =
                creator.mastering_luminance.unwrap_or((0.0001, 1000.0));
            Some(HdrMetadataSmpte2086 {
                display_primary_red: r,
                display_primary_green: g,
                display_primary_blue: b,
                white_point: w,
                max_luminance,
                min_luminance,
            })
        } else {
            None
        };
    let cll = creator.max_cll.filter(|&v| v > 0).map(|v| v as f32);
    let fall = creator.max_fall.filter(|&v| v > 0).map(|v| v as f32);
    let cta861_3 = if cll.is_some() || fall.is_some() {
        Some(HdrMetadataCta8613 {
            max_content_light_level: cll.unwrap_or(0.0),
            max_frame_average_light_level: fall.unwrap_or(0.0),
        })
    } else {
        None
    };
    HdrStaticMetadata {
        smpte2086,
        cta861_3,
    }
}

impl Dispatch2<WpImageDescriptionCreatorIccV1, CompositorState> for ColorCreatorIccUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wp_image_description_creator_icc_v1::Request::Create { image_description } = request
        {
            let obj = data_init.init(
                image_description,
                ImageDescUserData(ImageDescriptionData::not_ready()),
            );
            obj.failed(Cause::Unsupported, "ICC profiles not supported".into());
        }
    }
}

impl Dispatch2<WpImageDescriptionCreatorParamsV1, CompositorState> for ColorCreatorParamsUserData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            wp_image_description_creator_params_v1::Request::SetTfNamed { tf } => {
                handle_set_tf_named(&self.0, resource, tf);
            }
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                handle_set_primaries_named(&self.0, resource, primaries);
            }
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                handle_create_parametric(&self.0, state, image_description, data_init);
            }
            wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => handle_set_mastering_primaries(
                &self.0,
                resource,
                [(r_x, r_y), (g_x, g_y), (b_x, b_y), (w_x, w_y)],
            ),
            wp_image_description_creator_params_v1::Request::SetMasteringLuminance {
                min_lum,
                max_lum,
            } => handle_set_mastering_luminance(&self.0, resource, min_lum, max_lum),
            wp_image_description_creator_params_v1::Request::SetMaxCll { max_cll } => {
                handle_set_max_light(&self.0, resource, max_cll, true);
            }
            wp_image_description_creator_params_v1::Request::SetMaxFall { max_fall } => {
                handle_set_max_light(&self.0, resource, max_fall, false);
            }
            wp_image_description_creator_params_v1::Request::SetTfPower { .. }
            | wp_image_description_creator_params_v1::Request::SetPrimaries { .. }
            | wp_image_description_creator_params_v1::Request::SetLuminances { .. } => {
                resource.post_error(
                    wp_image_description_creator_params_v1::Error::UnsupportedFeature,
                    "custom parametric feature not advertised",
                );
            }
            _ => {}
        }
    }
}

fn handle_set_tf_named(
    lock: &Mutex<Option<ParametricCreatorData>>,
    resource: &WpImageDescriptionCreatorParamsV1,
    tf: wayland_server::WEnum<TransferFunction>,
) {
    let mut guard = lock.lock().unwrap();
    let Some(creator) = guard.as_mut() else {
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

fn handle_set_primaries_named(
    lock: &Mutex<Option<ParametricCreatorData>>,
    resource: &WpImageDescriptionCreatorParamsV1,
    primaries: wayland_server::WEnum<Primaries>,
) {
    let mut guard = lock.lock().unwrap();
    let Some(creator) = guard.as_mut() else {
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

fn handle_create_parametric(
    lock: &Mutex<Option<ParametricCreatorData>>,
    state: &mut CompositorState,
    image_description: wayland_server::New<
        wayland_protocols::wp::color_management::v1::server::wp_image_description_v1::WpImageDescriptionV1,
    >,
    data_init: &mut DataInit<'_, CompositorState>,
) {
    let Some(creator) = lock.lock().unwrap().take() else {
        let obj = data_init.init(
            image_description,
            ImageDescUserData(ImageDescriptionData::not_ready()),
        );
        obj.failed(Cause::Unsupported, "creator already consumed".into());
        return;
    };
    let primaries = creator.primaries.unwrap_or(Primaries::Srgb);
    let tf = creator.tf.unwrap_or(TransferFunction::Srgb);
    let dataspace = resolve_android_dataspace(primaries, tf);
    let hdr_metadata = build_hdr_metadata(&creator, primaries);
    create_ready_desc(
        state,
        image_description,
        data_init,
        ImageDescriptionData {
            ready: true,
            primaries,
            tf,
            dataspace,
            hdr_metadata,
        },
    );
}

fn handle_set_mastering_primaries(
    lock: &Mutex<Option<ParametricCreatorData>>,
    resource: &WpImageDescriptionCreatorParamsV1,
    coords: [(i32, i32); 4],
) {
    let mut guard = lock.lock().unwrap();
    let Some(creator) = guard.as_mut() else {
        return;
    };
    if creator.mastering_primaries.is_some() {
        resource.post_error(
            wp_image_description_creator_params_v1::Error::AlreadySet,
            "mastering display primaries already set",
        );
        return;
    }
    const SCALE: f32 = 1_000_000.0;
    creator.mastering_primaries = Some(coords.map(|(x, y)| HdrColorXy {
        x: x as f32 / SCALE,
        y: y as f32 / SCALE,
    }));
}

fn handle_set_mastering_luminance(
    lock: &Mutex<Option<ParametricCreatorData>>,
    resource: &WpImageDescriptionCreatorParamsV1,
    min_lum: u32,
    max_lum: u32,
) {
    let mut guard = lock.lock().unwrap();
    let Some(creator) = guard.as_mut() else {
        return;
    };
    if creator.mastering_luminance.is_some() {
        resource.post_error(
            wp_image_description_creator_params_v1::Error::AlreadySet,
            "mastering luminance already set",
        );
        return;
    }
    if u64::from(max_lum) * 10_000 <= u64::from(min_lum) {
        resource.post_error(
            wp_image_description_creator_params_v1::Error::InvalidLuminance,
            "max luminance must exceed min luminance",
        );
        return;
    }
    creator.mastering_luminance = Some((min_lum as f32 / 10_000.0, max_lum as f32));
}

fn handle_set_max_light(
    lock: &Mutex<Option<ParametricCreatorData>>,
    resource: &WpImageDescriptionCreatorParamsV1,
    value: u32,
    is_cll: bool,
) {
    let mut guard = lock.lock().unwrap();
    let Some(creator) = guard.as_mut() else {
        return;
    };
    let slot = if is_cll {
        &mut creator.max_cll
    } else {
        &mut creator.max_fall
    };
    if slot.is_some() {
        resource.post_error(
            wp_image_description_creator_params_v1::Error::AlreadySet,
            if is_cll {
                "max_cll already set"
            } else {
                "max_fall already set"
            },
        );
        return;
    }
    *slot = Some(value);
}
