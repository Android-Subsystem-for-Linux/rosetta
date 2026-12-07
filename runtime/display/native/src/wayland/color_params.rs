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
    let cta861_3 = if creator.max_cll.is_some() || creator.max_fall.is_some() {
        Some(HdrMetadataCta8613 {
            max_content_light_level: creator.max_cll.unwrap_or(0.0),
            max_frame_average_light_level: creator.max_fall.unwrap_or(0.0),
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
                let mut guard = self.0.lock().unwrap();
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
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                let mut guard = self.0.lock().unwrap();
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
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                let Some(creator) = self.0.lock().unwrap().take() else {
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
            wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                let mut guard = self.0.lock().unwrap();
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
                creator.mastering_primaries = Some([
                    HdrColorXy {
                        x: r_x as f32 / SCALE,
                        y: r_y as f32 / SCALE,
                    },
                    HdrColorXy {
                        x: g_x as f32 / SCALE,
                        y: g_y as f32 / SCALE,
                    },
                    HdrColorXy {
                        x: b_x as f32 / SCALE,
                        y: b_y as f32 / SCALE,
                    },
                    HdrColorXy {
                        x: w_x as f32 / SCALE,
                        y: w_y as f32 / SCALE,
                    },
                ]);
            }
            wp_image_description_creator_params_v1::Request::SetMasteringLuminance {
                min_lum,
                max_lum,
            } => {
                let mut guard = self.0.lock().unwrap();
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
            wp_image_description_creator_params_v1::Request::SetMaxCll { max_cll } => {
                if let Some(creator) = self.0.lock().unwrap().as_mut() {
                    creator.max_cll = (max_cll > 0).then_some(max_cll as f32);
                }
            }
            wp_image_description_creator_params_v1::Request::SetMaxFall { max_fall } => {
                if let Some(creator) = self.0.lock().unwrap().as_mut() {
                    creator.max_fall = (max_fall > 0).then_some(max_fall as f32);
                }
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
