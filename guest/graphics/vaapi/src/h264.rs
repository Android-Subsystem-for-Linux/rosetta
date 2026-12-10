//! Deterministic H.264 Annex-B SPS/PPS synthesis, slice parsing, and AU assembly.

use crate::bitstream::{BitReader, BitWriter, skip_start_code};
#[cfg(all(target_os = "linux", not(test)))]
use crate::{
    bitstream::emit_annexb_nalu,
    driver::DriverState,
    picture::{append_coded_slices, probe_first_slice, read_pod},
    sys,
};

#[cfg(any(all(target_os = "linux", not(test)), test))]
const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

#[cfg(all(target_os = "linux", not(test)))]
const ZIGZAG_8X8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[cfg(any(all(target_os = "linux", not(test)), test))]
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

#[cfg(any(all(target_os = "linux", not(test)), test))]
pub(crate) fn parse_slice_pps_id(nalu: &[u8]) -> (u32, u8) {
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

#[cfg(all(target_os = "linux", not(test)))]
fn has_custom_iq(iq: Option<&sys::VAIQMatrixBufferH264>, has_8x8: bool) -> bool {
    let Some(iq) = iq else { return false };
    if iq.ScalingList4x4.iter().flatten().any(|&v| v != 16) {
        return true;
    }
    has_8x8 && iq.ScalingList8x8.iter().flatten().any(|&v| v != 16)
}

#[cfg(all(target_os = "linux", not(test)))]
fn write_vui_restriction(w: &mut BitWriter, profile: sys::VAProfile, num_ref_frames: u8) {
    // Emit VUI bitstream_restriction so hardware decoders do not default to 16-frame DPB reorder delay.
    let max_reorder = if profile == sys::VAProfileH264ConstrainedBaseline
        || profile == sys::VAProfileH264Baseline
        || num_ref_frames <= 1
    {
        0
    } else {
        2
    };
    let max_dpb = u32::from(num_ref_frames).max(max_reorder);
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
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn build_sps(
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
    let level_idc = if mb_w * 16 > 3840 || mb_h * 16 > 2160 {
        52
    } else if mb_w * 16 > 1920 || mb_h * 16 > 1088 {
        51
    } else {
        41
    };

    w.write_bits(profile_idc, 8);
    w.write_bits(constraint, 8);
    w.write_bits(level_idc, 8);
    w.write_ue(0); // seq_parameter_set_id

    if profile_idc == 100 {
        let chroma = seq.chroma_format_idc().max(1);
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
    let height_map_minus1 = if frame_mbs_only != 0 {
        u32::from(pic.picture_height_in_mbs_minus1)
    } else {
        (mb_h / 2).saturating_sub(1)
    };
    w.write_ue(height_map_minus1);
    w.write_u1(frame_mbs_only);
    if frame_mbs_only == 0 {
        w.write_u1(seq.mb_adaptive_frame_field_flag());
    }
    w.write_u1(seq.direct_8x8_inference_flag());

    let (coded_w, coded_h) = (mb_w * 16, mb_h * 16);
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
    write_vui_restriction(&mut w, profile, pic.num_ref_frames);
    emit_annexb_nalu(&[0x67], &w.finish_rbsp())
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn build_pps(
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
    emit_annexb_nalu(&[0x68], &w.finish_rbsp())
}

#[cfg(all(target_os = "linux", not(test)))]
struct H264PictureInputs {
    pic: sys::VAPictureParameterBufferH264,
    iq: Option<sys::VAIQMatrixBufferH264>,
    first_sp: Option<sys::VASliceParameterBufferH264>,
    first_slice_id: sys::VABufferID,
}

#[cfg(all(target_os = "linux", not(test)))]
fn collect_h264_buffers(
    st: &DriverState,
    pic_bufs: &[sys::VABufferID],
) -> Result<H264PictureInputs, sys::VAStatus> {
    let mut pic = None;
    let mut iq = None;
    let mut first_sp = None;
    let mut first_slice_id = None;

    for &bid in pic_bufs {
        let Some(b) = st.buffers.get(&bid) else {
            continue;
        };
        match b.buf_type {
            sys::VAPictureParameterBufferType
                if (b.elem_size as usize)
                    >= std::mem::size_of::<sys::VAPictureParameterBufferH264>() =>
            {
                pic = read_pod(&b.data);
            }
            sys::VAIQMatrixBufferType
                if (b.elem_size as usize) >= std::mem::size_of::<sys::VAIQMatrixBufferH264>() =>
            {
                iq = read_pod(&b.data);
            }
            sys::VASliceParameterBufferType
                if first_sp.is_none()
                    && (b.elem_size as usize)
                        >= std::mem::size_of::<sys::VASliceParameterBufferH264>() =>
            {
                first_sp = read_pod(&b.data);
            }
            sys::VASliceDataBufferType if first_slice_id.is_none() => {
                first_slice_id = Some(bid);
            }
            _ => {}
        }
    }
    Ok(H264PictureInputs {
        pic: pic.ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?,
        iq,
        first_sp,
        first_slice_id: first_slice_id
            .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?,
    })
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn pack_frame(
    st: &mut DriverState,
    ctx_id: sys::VAContextID,
) -> Result<bool, sys::VAStatus> {
    let (profile, width, height, pic_bufs) = {
        let c = st
            .contexts
            .get(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        (c.profile, c.width, c.height, c.pic_bufs.clone())
    };
    let inputs = collect_h264_buffers(st, &pic_bufs)?;
    let probe = probe_first_slice(
        st,
        inputs.first_slice_id,
        inputs
            .first_sp
            .map(|sp| (sp.slice_data_offset, sp.slice_data_size)),
    )?;
    let (pps_id, nal_type) = parse_slice_pps_id(probe);
    let keyframe = nal_type == 5;

    let (def_l0, def_l1) = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        if let Some(sp) = inputs.first_sp {
            let stype = sp.slice_type % 5;
            if stype == 0 || stype == 3 {
                c.last_def_l0 = sp.num_ref_idx_l0_active_minus1;
            } else if stype == 1 {
                c.last_def_l0 = sp.num_ref_idx_l0_active_minus1;
                c.last_def_l1 = sp.num_ref_idx_l1_active_minus1;
            }
        }
        (c.last_def_l0, c.last_def_l1)
    };

    let sps = build_sps(profile, &inputs.pic, width, height);
    let pps = build_pps(
        profile,
        &inputs.pic,
        inputs.iq.as_ref(),
        pps_id,
        def_l0,
        def_l1,
    );
    if sps.is_empty() || pps.is_empty() {
        return Err(sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus);
    }

    let mut staging = {
        let c = st
            .contexts
            .get_mut(&ctx_id)
            .ok_or(sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus)?;
        let mut s = std::mem::take(&mut c.staging);
        s.clear();
        let emit_sps = sps != c.last_sps || keyframe;
        if emit_sps {
            s.extend_from_slice(&sps);
            c.last_sps = sps;
        }
        if emit_sps || pps != c.last_pps {
            s.extend_from_slice(&pps);
            c.last_pps = pps;
        }
        s
    };

    append_coded_slices::<sys::VASliceParameterBufferH264>(st, &pic_bufs, &mut staging, |sp| {
        (sp.slice_data_offset, sp.slice_data_size)
    });

    let ok = !staging.is_empty();
    if let Some(c) = st.contexts.get_mut(&ctx_id) {
        c.staging = staging;
    }
    if ok {
        Ok(keyframe)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::emit_annexb_nalu;

    #[test]
    fn parse_h264_slice_header_pps_id_and_nal_type() {
        let mut w = BitWriter::with_capacity(16);
        w.write_ue(0); // first_mb_in_slice
        w.write_ue(7); // slice_type (I)
        w.write_ue(19); // pic_parameter_set_id
        let idr = emit_annexb_nalu(&[0x65], &w.finish_rbsp());
        assert_eq!(parse_slice_pps_id(&idr), (19, 5));

        let mut w2 = BitWriter::with_capacity(16);
        w2.write_ue(12);
        w2.write_ue(0);
        w2.write_ue(300); // > 255 -> clamped to 0
        let non_idr = emit_annexb_nalu(&[0x41], &w2.finish_rbsp());
        assert_eq!(parse_slice_pps_id(&non_idr), (0, 1));
        assert_eq!(parse_slice_pps_id(&[0, 0, 0, 1, 0x65]), (0, 0));
    }

    #[test]
    fn scaling_list_zero_substitution_and_wrap_around() {
        let mut raster = [16u8; 16];
        raster[0] = 0; // substituted to 16 -> delta +8 from initial 8
        raster[1] = 250; // delta 234 -> wraps to -22
        let mut w = BitWriter::with_capacity(32);
        write_scaling_list(&mut w, &raster, &ZIGZAG_4X4);
        let rbsp = w.finish_rbsp();
        let mut r = BitReader::new(&rbsp);
        // +8 -> se code 15; -22 -> se code 44.
        assert_eq!(r.read_ue(), 15);
        assert_eq!(r.read_ue(), 44);
    }
}
