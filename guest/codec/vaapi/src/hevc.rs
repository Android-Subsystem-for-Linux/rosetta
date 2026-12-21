//! Deterministic HEVC (H.265) Annex-B VPS/SPS/PPS synthesis, slice header RPS rewriting, and AU
//! assembly.

mod rps;
mod slice;
#[cfg(test)]
mod test_parser;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_suffix;

use crate::bitstream::{BitReader, BitWriter, skip_start_code};
#[cfg(all(target_os = "linux", not(test)))]
use crate::{
    bitstream::{append_annexb_slice, emit_annexb_nalu},
    driver::{Buffer, Context},
    picture::{probe_first_slice, read_pod},
    sys,
};
#[cfg(all(target_os = "linux", not(test)))]
use rps::{HevcRefPic, SliceHint};
#[cfg(all(target_os = "linux", not(test)))]
use slice::{HevcSliceContext, rewrite_annexb_slices, rewrite_slice_nalu};
#[cfg(all(target_os = "linux", not(test)))]
use std::collections::HashMap;

#[cfg(all(target_os = "linux", not(test)))]
const _: () = {
    assert!(rps::REF_INVALID == sys::VA_PICTURE_HEVC_INVALID);
    assert!(rps::REF_LONG_TERM == sys::VA_PICTURE_HEVC_LONG_TERM_REFERENCE);
    assert!(rps::REF_ST_CURR_BEFORE == sys::VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE);
    assert!(rps::REF_ST_CURR_AFTER == sys::VA_PICTURE_HEVC_RPS_ST_CURR_AFTER);
    assert!(rps::REF_LT_CURR == sys::VA_PICTURE_HEVC_RPS_LT_CURR);
};

#[cfg(any(all(target_os = "linux", not(test)), test))]
fn write_profile_tier_level(w: &mut BitWriter, profile_idc: u32, level_idc: u32) {
    w.write_bits(0, 2); // general_profile_space
    w.write_u1(0); // general_tier_flag
    w.write_bits(profile_idc, 5); // 1=Main, 2=Main10
    for i in 0..32u32 {
        w.write_u1(u32::from(i == profile_idc));
    }
    w.write_u1(1); // general_progressive_source_flag
    w.write_u1(0); // general_interlaced_source_flag
    w.write_u1(0); // general_non_packed_constraint_flag
    w.write_u1(1); // general_frame_only_constraint_flag
    w.write_bits(0, 22);
    w.write_bits(0, 22); // 44 reserved zero bits
    w.write_bits(level_idc, 8);
}

#[cfg(any(all(target_os = "linux", not(test)), test))]
pub(crate) fn parse_slice_pps_id(nalu: &[u8]) -> (u32, u8) {
    let skip = skip_start_code(nalu);
    if skip + 3 > nalu.len() {
        return (0, 0);
    }
    let nut = (nalu[skip] >> 1) & 0x3f;
    let mut r = BitReader::new(&nalu[skip + 2..]);
    let _ = r.read_u1(); // first_slice_segment_in_pic_flag
    if (16..=23).contains(&nut) {
        let _ = r.read_u1(); // no_output_of_prior_pics_flag
    }
    let pps_id = r.read_ue();
    (if pps_id > 63 { 0 } else { pps_id }, nut)
}

#[cfg(all(target_os = "linux", not(test)))]
fn profile_and_level(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferHEVC,
) -> (u32, u32) {
    let profile_idc = if profile == sys::VAProfileHEVCMain10 || pic.bit_depth_luma_minus8 > 0 {
        2
    } else {
        1
    };
    let level_idc = if pic.pic_width_in_luma_samples > 1920 || pic.pic_height_in_luma_samples > 1080
    {
        153
    } else {
        123
    };
    (profile_idc, level_idc)
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn build_vps(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferHEVC,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(64);
    // SAFETY: `pic_fields.bits` is the standard bitfield view populated by libva clients.
    let pf = unsafe { pic.pic_fields.bits };
    let (profile_idc, level_idc) = profile_and_level(profile, pic);

    w.write_bits(0, 4); // vps_video_parameter_set_id
    w.write_u1(1); // vps_base_layer_internal_flag
    w.write_u1(1); // vps_base_layer_available_flag
    w.write_bits(0, 6); // vps_max_layers_minus1
    w.write_bits(0, 3); // vps_max_sub_layers_minus1
    w.write_u1(1); // vps_temporal_id_nesting_flag
    w.write_bits(0xffff, 16);
    write_profile_tier_level(&mut w, profile_idc, level_idc);

    w.write_u1(1); // vps_sub_layer_ordering_info_present_flag
    let max_dpb = u32::from(pic.sps_max_dec_pic_buffering_minus1);
    let max_reorder = if pf.NoPicReorderingFlag() != 0 {
        0
    } else {
        max_dpb
    };
    w.write_ue(max_dpb);
    w.write_ue(max_reorder);
    w.write_ue(0); // vps_max_latency_increase_plus1
    w.write_bits(0, 6); // vps_max_layer_id
    w.write_ue(0); // vps_num_layer_sets_minus1
    w.write_u1(0); // vps_timing_info_present_flag
    w.write_u1(0); // vps_extension_flag

    emit_annexb_nalu(&[32 << 1, 0x01], &w.finish_rbsp())
}

#[cfg(any(all(target_os = "linux", not(test)), test))]
fn write_sps_ref_pic_sets_inline_only(w: &mut BitWriter, long_term_ref_pics_present: bool) {
    // Non-IDR independent slice headers carry rewritten inline ST-RPS and LT-RPS derived from
    // `VAPictureParameterBufferHEVC`, so synthesized SPS always declares 0 SPS RPS entries.
    w.write_ue(0); // num_short_term_ref_pic_sets
    w.write_u1(u32::from(long_term_ref_pics_present));
    if long_term_ref_pics_present {
        w.write_ue(0); // num_long_term_ref_pics_sps
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn write_sps_ref_pic_sets(w: &mut BitWriter, pic: &sys::VAPictureParameterBufferHEVC) {
    // SAFETY: `slice_parsing_fields.bits` is a standard libva bitfield view.
    let spf = unsafe { pic.slice_parsing_fields.bits };
    write_sps_ref_pic_sets_inline_only(w, spf.long_term_ref_pics_present_flag() != 0);
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn build_sps(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferHEVC,
    display_w: u32,
    display_h: u32,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(256);
    // SAFETY: `pic_fields.bits` and `slice_parsing_fields.bits` are standard libva bitfield views.
    let (pf, spf) = unsafe { (pic.pic_fields.bits, pic.slice_parsing_fields.bits) };
    let (profile_idc, level_idc) = profile_and_level(profile, pic);

    w.write_bits(0, 4); // sps_video_parameter_set_id
    w.write_bits(0, 3); // sps_max_sub_layers_minus1
    w.write_u1(1); // sps_temporal_id_nesting_flag
    write_profile_tier_level(&mut w, profile_idc, level_idc);

    w.write_ue(0); // sps_seq_parameter_set_id
    let chroma = pf.chroma_format_idc().max(1);
    w.write_ue(chroma);
    if chroma == 3 {
        w.write_u1(pf.separate_colour_plane_flag());
    }
    let (cw, ch) = (
        u32::from(pic.pic_width_in_luma_samples),
        u32::from(pic.pic_height_in_luma_samples),
    );
    w.write_ue(cw);
    w.write_ue(ch);

    let crop = (display_w > 0 && display_w < cw) || (display_h > 0 && display_h < ch);
    w.write_u1(u32::from(crop));
    if crop {
        let sub_x = if chroma == 1 || chroma == 2 { 2 } else { 1 };
        let sub_y = if chroma == 1 { 2 } else { 1 };
        w.write_ue(0);
        w.write_ue(if display_w > 0 && display_w < cw {
            (cw - display_w) / sub_x
        } else {
            0
        });
        w.write_ue(0);
        w.write_ue(if display_h > 0 && display_h < ch {
            (ch - display_h) / sub_y
        } else {
            0
        });
    }

    w.write_ue(u32::from(pic.bit_depth_luma_minus8));
    w.write_ue(u32::from(pic.bit_depth_chroma_minus8));
    w.write_ue(u32::from(pic.log2_max_pic_order_cnt_lsb_minus4));
    w.write_u1(1); // sps_sub_layer_ordering_info_present_flag
    let max_dpb = u32::from(pic.sps_max_dec_pic_buffering_minus1);
    let max_reorder = if pf.NoPicReorderingFlag() != 0 {
        0
    } else {
        max_dpb
    };
    w.write_ue(max_dpb);
    w.write_ue(max_reorder);
    w.write_ue(0);

    w.write_ue(u32::from(pic.log2_min_luma_coding_block_size_minus3));
    w.write_ue(u32::from(pic.log2_diff_max_min_luma_coding_block_size));
    w.write_ue(u32::from(pic.log2_min_transform_block_size_minus2));
    w.write_ue(u32::from(pic.log2_diff_max_min_transform_block_size));
    w.write_ue(u32::from(pic.max_transform_hierarchy_depth_inter));
    w.write_ue(u32::from(pic.max_transform_hierarchy_depth_intra));

    w.write_u1(pf.scaling_list_enabled_flag());
    if pf.scaling_list_enabled_flag() != 0 {
        w.write_u1(0); // sps_scaling_list_data_present_flag
    }
    w.write_u1(pf.amp_enabled_flag());
    w.write_u1(spf.sample_adaptive_offset_enabled_flag());
    w.write_u1(pf.pcm_enabled_flag());
    if pf.pcm_enabled_flag() != 0 {
        w.write_bits(u32::from(pic.pcm_sample_bit_depth_luma_minus1), 4);
        w.write_bits(u32::from(pic.pcm_sample_bit_depth_chroma_minus1), 4);
        w.write_ue(u32::from(pic.log2_min_pcm_luma_coding_block_size_minus3));
        w.write_ue(u32::from(pic.log2_diff_max_min_pcm_luma_coding_block_size));
        w.write_u1(pf.pcm_loop_filter_disabled_flag());
    }

    write_sps_ref_pic_sets(&mut w, pic);
    w.write_u1(spf.sps_temporal_mvp_enabled_flag());
    w.write_u1(pf.strong_intra_smoothing_enabled_flag());
    w.write_u1(0); // vui_parameters_present_flag
    w.write_u1(0); // sps_extension_present_flag

    emit_annexb_nalu(&[33 << 1, 0x01], &w.finish_rbsp())
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn build_pps(pic: &sys::VAPictureParameterBufferHEVC, pps_id: u32) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(128);
    // SAFETY: `pic_fields.bits` and `slice_parsing_fields.bits` are standard libva bitfield views.
    let (pf, spf) = unsafe { (pic.pic_fields.bits, pic.slice_parsing_fields.bits) };

    w.write_ue(pps_id);
    w.write_ue(0); // pps_seq_parameter_set_id
    w.write_u1(spf.dependent_slice_segments_enabled_flag());
    w.write_u1(spf.output_flag_present_flag());
    w.write_bits(u32::from(pic.num_extra_slice_header_bits), 3);
    w.write_u1(pf.sign_data_hiding_enabled_flag());
    w.write_u1(spf.cabac_init_present_flag());
    w.write_ue(u32::from(pic.num_ref_idx_l0_default_active_minus1));
    w.write_ue(u32::from(pic.num_ref_idx_l1_default_active_minus1));
    w.write_se(i32::from(pic.init_qp_minus26));
    w.write_u1(pf.constrained_intra_pred_flag());
    w.write_u1(pf.transform_skip_enabled_flag());
    w.write_u1(pf.cu_qp_delta_enabled_flag());
    if pf.cu_qp_delta_enabled_flag() != 0 {
        w.write_ue(u32::from(pic.diff_cu_qp_delta_depth));
    }
    w.write_se(i32::from(pic.pps_cb_qp_offset));
    w.write_se(i32::from(pic.pps_cr_qp_offset));
    w.write_u1(spf.pps_slice_chroma_qp_offsets_present_flag());
    w.write_u1(pf.weighted_pred_flag());
    w.write_u1(pf.weighted_bipred_flag());
    w.write_u1(pf.transquant_bypass_enabled_flag());
    w.write_u1(pf.tiles_enabled_flag());
    w.write_u1(pf.entropy_coding_sync_enabled_flag());
    if pf.tiles_enabled_flag() != 0 {
        let cols = pic.num_tile_columns_minus1.min(19);
        let rows = pic.num_tile_rows_minus1.min(21);
        w.write_ue(u32::from(cols));
        w.write_ue(u32::from(rows));
        w.write_u1(0); // uniform_spacing_flag = 0 -> explicit sizes
        for &col_w in pic.column_width_minus1.iter().take(usize::from(cols)) {
            w.write_ue(u32::from(col_w));
        }
        for &row_h in pic.row_height_minus1.iter().take(usize::from(rows)) {
            w.write_ue(u32::from(row_h));
        }
        w.write_u1(pf.loop_filter_across_tiles_enabled_flag());
    }
    w.write_u1(pf.pps_loop_filter_across_slices_enabled_flag());
    let deblock_ctrl = spf.deblocking_filter_override_enabled_flag() != 0
        || spf.pps_disable_deblocking_filter_flag() != 0
        || pic.pps_beta_offset_div2 != 0
        || pic.pps_tc_offset_div2 != 0;
    w.write_u1(u32::from(deblock_ctrl));
    if deblock_ctrl {
        w.write_u1(spf.deblocking_filter_override_enabled_flag());
        w.write_u1(spf.pps_disable_deblocking_filter_flag());
        if spf.pps_disable_deblocking_filter_flag() == 0 {
            w.write_se(i32::from(pic.pps_beta_offset_div2));
            w.write_se(i32::from(pic.pps_tc_offset_div2));
        }
    }
    w.write_u1(0); // pps_scaling_list_data_present_flag
    w.write_u1(spf.lists_modification_present_flag());
    w.write_ue(u32::from(pic.log2_parallel_merge_level_minus2));
    w.write_u1(spf.slice_segment_header_extension_present_flag());
    w.write_u1(0); // pps_extension_present_flag

    emit_annexb_nalu(&[34 << 1, 0x01], &w.finish_rbsp())
}

#[cfg(all(target_os = "linux", not(test)))]
struct HevcPictureInputs {
    pic: sys::VAPictureParameterBufferHEVC,
    first_sp: Option<sys::VASliceParameterBufferHEVC>,
    first_slice_id: sys::VABufferID,
}

#[cfg(all(target_os = "linux", not(test)))]
fn collect_hevc_buffers(
    buffers: &HashMap<sys::VABufferID, Buffer>,
    pic_bufs: &[sys::VABufferID],
) -> Result<HevcPictureInputs, sys::VAStatus> {
    let mut pic = None;
    let mut first_sp = None;
    let mut first_slice_id = None;

    for &bid in pic_bufs {
        let Some(b) = buffers.get(&bid) else {
            continue;
        };
        match b.buf_type {
            sys::VAPictureParameterBufferType
                if (b.elem_size as usize)
                    >= std::mem::size_of::<sys::VAPictureParameterBufferHEVC>() =>
            {
                pic = read_pod(&b.data);
            }
            sys::VASliceParameterBufferType
                if first_sp.is_none()
                    && (b.elem_size as usize)
                        >= std::mem::size_of::<sys::VASliceParameterBufferHEVC>() =>
            {
                first_sp = read_pod(&b.data);
            }
            sys::VASliceDataBufferType if first_slice_id.is_none() => {
                first_slice_id = Some(bid);
            }
            _ => {}
        }
    }
    Ok(HevcPictureInputs {
        pic: pic.ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?,
        first_sp,
        first_slice_id: first_slice_id
            .ok_or(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?,
    })
}

#[cfg(all(target_os = "linux", not(test)))]
fn build_slice_context(pic: &sys::VAPictureParameterBufferHEVC) -> HevcSliceContext {
    // SAFETY: `pic_fields.bits` and `slice_parsing_fields.bits` are standard libva bitfield views.
    let (pf, spf) = unsafe { (pic.pic_fields.bits, pic.slice_parsing_fields.bits) };
    let chroma = pf.chroma_format_idc().max(1) as u8;
    let separate_plane = chroma == 3 && pf.separate_colour_plane_flag() != 0;
    let mut refs = [None; 15];
    for (dst, src) in refs.iter_mut().zip(pic.ReferenceFrames.iter()) {
        if src.picture_id != sys::VA_INVALID_SURFACE
            && (src.flags & sys::VA_PICTURE_HEVC_INVALID) == 0
        {
            *dst = Some(HevcRefPic {
                pic_order_cnt: src.pic_order_cnt,
                flags: src.flags,
            });
        }
    }
    HevcSliceContext {
        curr_poc: pic.CurrPic.pic_order_cnt,
        refs,
        pic_size_in_ctbs_y: HevcSliceContext::pic_size_in_ctbs(
            pic.pic_width_in_luma_samples,
            pic.pic_height_in_luma_samples,
            pic.log2_min_luma_coding_block_size_minus3,
            pic.log2_diff_max_min_luma_coding_block_size,
        ),
        chroma_array_type: if separate_plane { 0 } else { chroma },
        poc_bits: (u32::from(pic.log2_max_pic_order_cnt_lsb_minus4) + 4).clamp(4, 16),
        orig_num_st_rps: pic.num_short_term_ref_pic_sets,
        orig_num_lt_rps_sps: pic.num_long_term_ref_pic_sps,
        st_rps_bits: pic.st_rps_bits,
        num_extra_slice_header_bits: pic.num_extra_slice_header_bits,
        num_ref_idx_l0_default_active_minus1: pic.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1: pic.num_ref_idx_l1_default_active_minus1,
        lists_modification_present: spf.lists_modification_present_flag() != 0,
        long_term_ref_pics_present: spf.long_term_ref_pics_present_flag() != 0,
        sps_temporal_mvp_enabled: spf.sps_temporal_mvp_enabled_flag() != 0,
        cabac_init_present: spf.cabac_init_present_flag() != 0,
        output_flag_present: spf.output_flag_present_flag() != 0,
        dependent_slice_segments_enabled: spf.dependent_slice_segments_enabled_flag() != 0,
        separate_colour_plane: separate_plane,
        sample_adaptive_offset_enabled: spf.sample_adaptive_offset_enabled_flag() != 0,
        weighted_pred: pf.weighted_pred_flag() != 0,
        weighted_bipred: pf.weighted_bipred_flag() != 0,
        pps_slice_chroma_qp_offsets_present: spf.pps_slice_chroma_qp_offsets_present_flag() != 0,
        deblocking_filter_override_enabled: spf.deblocking_filter_override_enabled_flag() != 0,
        pps_disable_deblocking_filter: spf.pps_disable_deblocking_filter_flag() != 0,
        pps_loop_filter_across_slices_enabled: pf.pps_loop_filter_across_slices_enabled_flag() != 0,
        tiles_enabled: pf.tiles_enabled_flag() != 0,
        entropy_coding_sync_enabled: pf.entropy_coding_sync_enabled_flag() != 0,
        slice_segment_header_extension_present: spf.slice_segment_header_extension_present_flag()
            != 0,
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn append_hevc_slices(
    buffers: &HashMap<sys::VABufferID, Buffer>,
    pic_bufs: &[sys::VABufferID],
    slice_ctx: &HevcSliceContext,
    staging: &mut Vec<u8>,
) -> Result<(), sys::VAStatus> {
    let mut pending_sp_id: Option<sys::VABufferID> = None;
    let mut wrote_slice = false;
    for &bid in pic_bufs {
        let Some(b) = buffers.get(&bid) else {
            continue;
        };
        if b.buf_type == sys::VASliceParameterBufferType {
            pending_sp_id = Some(bid);
        } else if b.buf_type == sys::VASliceDataBufferType {
            let total = (b.elem_size as usize).saturating_mul(b.num_elements as usize);
            let slice_data = b.data.get(..total).unwrap_or(&[]);
            if let Some(sp_buf) = pending_sp_id.take().and_then(|id| buffers.get(&id))
                && (sp_buf.elem_size as usize)
                    >= std::mem::size_of::<sys::VASliceParameterBufferHEVC>()
            {
                let stride = sp_buf.elem_size as usize;
                for j in 0..(sp_buf.num_elements as usize) {
                    let Some(sp) = j
                        .checked_mul(stride)
                        .and_then(|off| sp_buf.data.get(off..))
                        .and_then(read_pod::<sys::VASliceParameterBufferHEVC>)
                    else {
                        continue;
                    };
                    let (off, sz) = (sp.slice_data_offset as usize, sp.slice_data_size as usize);
                    if sz > 0
                        && let Some(end) = off.checked_add(sz)
                        && end <= slice_data.len()
                    {
                        let nalu = &slice_data[off..end];
                        if slice_ctx.needs_rps_rewrite() {
                            let hint = SliceHint {
                                ref_pic_list: sp.RefPicList,
                            };
                            rewrite_slice_nalu(nalu, slice_ctx, Some(&hint), staging).map_err(
                                |_| sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus,
                            )?;
                        } else {
                            append_annexb_slice(staging, nalu);
                        }
                        wrote_slice = true;
                    }
                }
            } else if !slice_data.is_empty() {
                rewrite_annexb_slices(slice_data, slice_ctx, staging)
                    .map_err(|_| sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)?;
                wrote_slice = true;
            }
        }
    }
    if wrote_slice {
        Ok(())
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}

#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn pack_frame(
    c: &mut Context,
    buffers: &HashMap<sys::VABufferID, Buffer>,
) -> Result<bool, sys::VAStatus> {
    let inputs = collect_hevc_buffers(buffers, &c.pic_bufs)?;
    let probe = probe_first_slice(
        buffers,
        inputs.first_slice_id,
        inputs
            .first_sp
            .map(|sp| (sp.slice_data_offset, sp.slice_data_size)),
    )?;
    let (pps_id, nut) = parse_slice_pps_id(probe);
    let keyframe = (16..=21).contains(&nut);

    let vps = build_vps(c.profile, &inputs.pic);
    let sps = build_sps(c.profile, &inputs.pic, c.width, c.height);
    let pps = build_pps(&inputs.pic, pps_id);

    c.staging.clear();
    let emit_vsps = vps != c.last_vps || sps != c.last_sps || keyframe;
    if emit_vsps {
        c.staging.extend_from_slice(&vps);
        c.staging.extend_from_slice(&sps);
    }
    if emit_vsps || pps != c.last_pps {
        c.staging.extend_from_slice(&pps);
    }

    let slice_ctx = build_slice_context(&inputs.pic);
    append_hevc_slices(buffers, &c.pic_bufs, &slice_ctx, &mut c.staging)?;

    if emit_vsps {
        c.last_vps = vps;
        c.last_sps = sps;
    }
    if emit_vsps || pps != c.last_pps {
        c.last_pps = pps;
    }

    if !c.staging.is_empty() {
        Ok(keyframe)
    } else {
        Err(sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus)
    }
}
