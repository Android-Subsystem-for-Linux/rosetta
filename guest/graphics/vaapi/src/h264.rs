//! Deterministic H.264 Annex-B SPS/PPS synthesis and slice header parsing for VA-API VLD.

use crate::{
    bitstream::{BitReader, BitWriter, emit_annexb_nalu, skip_start_code},
    sys,
};

const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

const ZIGZAG_8X8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn has_custom_iq(iq: Option<&sys::VAIQMatrixBufferH264>, has_8x8: bool) -> bool {
    let Some(iq) = iq else { return false };
    if iq.ScalingList4x4.iter().flatten().any(|&v| v != 16) {
        return true;
    }
    has_8x8 && iq.ScalingList8x8.iter().flatten().any(|&v| v != 16)
}

fn write_scaling_list(w: &mut BitWriter, raster: &[u8], zigzag: &[usize]) {
    let mut last_scale = 8i32;
    for &idx in zigzag {
        let mut next_scale = i32::from(raster[idx]);
        if next_scale == 0 {
            next_scale = 16;
        }
        let mut delta = next_scale - last_scale;
        if delta > 127 {
            delta -= 256;
        } else if delta < -128 {
            delta += 256;
        }
        w.write_se(delta);
        last_scale = next_scale;
    }
}

pub fn parse_slice_pps_id(nalu: &[u8]) -> (u32, u8) {
    let skip = skip_start_code(nalu);
    if skip + 2 > nalu.len() {
        return (0, 0);
    }
    let nal_type = nalu[skip] & 0x1f;
    let mut r = BitReader::new(&nalu[skip + 1..]);
    let _ = r.read_ue(); // first_mb_in_slice
    let _ = r.read_ue(); // slice_type
    let pps_id = r.read_ue();
    (if pps_id > 255 { 0 } else { pps_id }, nal_type)
}

pub fn build_sps(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferH264,
    display_w: u32,
    display_h: u32,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(128);
    // SAFETY: `seq_fields.bits` is the standard bitfield view populated by libva clients.
    let seq = unsafe { pic.seq_fields.bits };

    let (profile_idc, constraint) = match profile {
        sys::VAProfileH264ConstrainedBaseline => (66u32, 0xc0u32),
        sys::VAProfileH264Baseline => (66, 0x80),
        sys::VAProfileH264Main => (77, 0x40),
        _ => (100, 0),
    };

    let mb_w = u32::from(pic.picture_width_in_mbs_minus1) + 1;
    let mb_h = u32::from(pic.picture_height_in_mbs_minus1) + 1;
    let mut level_idc = 41u32;
    if mb_w * 16 > 1920 || mb_h * 16 > 1088 {
        level_idc = 51;
    }
    if mb_w * 16 > 3840 || mb_h * 16 > 2160 {
        level_idc = 52;
    }

    w.write_bits(profile_idc, 8);
    w.write_bits(constraint, 8);
    w.write_bits(level_idc, 8);
    w.write_ue(0); // seq_parameter_set_id

    if profile_idc == 100 {
        let chroma = if seq.chroma_format_idc() == 0 {
            1
        } else {
            seq.chroma_format_idc()
        };
        w.write_ue(chroma);
        if chroma == 3 {
            w.write_u1(seq.residual_colour_transform_flag());
        }
        w.write_ue(u32::from(pic.bit_depth_luma_minus8));
        w.write_ue(u32::from(pic.bit_depth_chroma_minus8));
        w.write_u1(0); // qpprime_y_zero_transform_bypass_flag
        w.write_u1(0); // seq_scaling_matrix_present_flag
    }

    w.write_ue(seq.log2_max_frame_num_minus4());
    let poc_type = seq.pic_order_cnt_type();
    w.write_ue(poc_type);
    if poc_type == 0 {
        w.write_ue(seq.log2_max_pic_order_cnt_lsb_minus4());
    } else if poc_type == 1 {
        w.write_u1(seq.delta_pic_order_always_zero_flag());
        w.write_se(0);
        w.write_se(0);
        w.write_ue(0);
    }

    w.write_ue(u32::from(pic.num_ref_frames));
    w.write_u1(seq.gaps_in_frame_num_value_allowed_flag());
    w.write_ue(u32::from(pic.picture_width_in_mbs_minus1));

    let frame_mbs_only = seq.frame_mbs_only_flag();
    let height_in_map_units_minus1 = if frame_mbs_only != 0 {
        u32::from(pic.picture_height_in_mbs_minus1)
    } else {
        (mb_h / 2).saturating_sub(1)
    };
    w.write_ue(height_in_map_units_minus1);
    w.write_u1(frame_mbs_only);
    if frame_mbs_only == 0 {
        w.write_u1(seq.mb_adaptive_frame_field_flag());
    }
    w.write_u1(seq.direct_8x8_inference_flag());

    let coded_w = mb_w * 16;
    let coded_h = mb_h * 16;
    let crop_unit_y = if frame_mbs_only != 0 { 2 } else { 4 };
    let need_crop =
        (display_w > 0 && display_w < coded_w) || (display_h > 0 && display_h < coded_h);
    w.write_u1(u32::from(need_crop));
    if need_crop {
        let crop_r = if display_w > 0 && display_w < coded_w {
            (coded_w - display_w) / 2
        } else {
            0
        };
        let crop_b = if display_h > 0 && display_h < coded_h {
            (coded_h - display_h) / crop_unit_y
        } else {
            0
        };
        w.write_ue(0);
        w.write_ue(crop_r);
        w.write_ue(0);
        w.write_ue(crop_b);
    }

    // Emit VUI bitstream_restriction so hardware decoders do not default to 16-frame DPB reorder delay.
    let max_reorder = if profile == sys::VAProfileH264ConstrainedBaseline
        || profile == sys::VAProfileH264Baseline
        || pic.num_ref_frames <= 1
    {
        0
    } else {
        2
    };
    let max_dpb = u32::from(pic.num_ref_frames).max(max_reorder);
    w.write_u1(1); // vui_parameters_present_flag
    w.write_u1(0); // aspect_ratio_info_present_flag
    w.write_u1(0); // overscan_info_present_flag
    w.write_u1(0); // video_signal_type_present_flag
    w.write_u1(0); // chroma_loc_info_present_flag
    w.write_u1(0); // timing_info_present_flag
    w.write_u1(0); // nal_hrd_parameters_present_flag
    w.write_u1(0); // vcl_hrd_parameters_present_flag
    w.write_u1(0); // pic_struct_present_flag
    w.write_u1(1); // bitstream_restriction_flag
    w.write_u1(1); // motion_vectors_over_pic_boundaries_flag
    w.write_ue(0); // max_bytes_per_pic_denom
    w.write_ue(0); // max_bits_per_mb_denom
    w.write_ue(11); // log2_max_mv_length_horizontal
    w.write_ue(11); // log2_max_mv_length_vertical
    w.write_ue(max_reorder);
    w.write_ue(max_dpb);

    let rbsp = w.finish_rbsp();
    emit_annexb_nalu(&[0x67], &rbsp)
}

#[allow(clippy::too_many_arguments)]
pub fn build_pps(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferH264,
    iq: Option<&sys::VAIQMatrixBufferH264>,
    pps_id: u32,
    default_l0_minus1: u8,
    default_l1_minus1: u8,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(256);
    // SAFETY: `pic_fields.bits` is the standard bitfield view populated by libva clients.
    let pf = unsafe { pic.pic_fields.bits };

    w.write_ue(pps_id);
    w.write_ue(0); // seq_parameter_set_id
    w.write_u1(pf.entropy_coding_mode_flag());
    w.write_u1(pf.pic_order_present_flag());
    w.write_ue(0); // num_slice_groups_minus1
    w.write_ue(u32::from(default_l0_minus1));
    w.write_ue(u32::from(default_l1_minus1));
    w.write_u1(pf.weighted_pred_flag());
    w.write_bits(pf.weighted_bipred_idc(), 2);
    w.write_se(i32::from(pic.pic_init_qp_minus26));
    w.write_se(i32::from(pic.pic_init_qs_minus26));
    w.write_se(i32::from(pic.chroma_qp_index_offset));
    w.write_u1(pf.deblocking_filter_control_present_flag());
    w.write_u1(pf.constrained_intra_pred_flag());
    w.write_u1(pf.redundant_pic_cnt_present_flag());

    let t8x8 = pf.transform_8x8_mode_flag() != 0;
    let custom_iq = has_custom_iq(iq, t8x8);
    let diff_chroma_qp = pic.second_chroma_qp_index_offset != pic.chroma_qp_index_offset;
    if profile == sys::VAProfileH264High || t8x8 || custom_iq || diff_chroma_qp {
        w.write_u1(u32::from(t8x8));
        w.write_u1(u32::from(custom_iq));
        if let (true, Some(iq)) = (custom_iq, iq) {
            for list in &iq.ScalingList4x4 {
                w.write_u1(1);
                write_scaling_list(&mut w, list, &ZIGZAG_4X4);
            }
            if t8x8 {
                for list in &iq.ScalingList8x8 {
                    w.write_u1(1);
                    write_scaling_list(&mut w, list, &ZIGZAG_8X8);
                }
            }
        }
        w.write_se(i32::from(pic.second_chroma_qp_index_offset));
    }

    let rbsp = w.finish_rbsp();
    emit_annexb_nalu(&[0x68], &rbsp)
}
