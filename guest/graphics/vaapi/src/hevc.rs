//! Deterministic HEVC (H.265) Annex-B VPS/SPS/PPS synthesis and slice parsing for VA-API VLD.

use crate::{
    bitstream::{BitReader, BitWriter, emit_annexb_nalu, skip_start_code},
    sys,
};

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

pub fn parse_slice_pps_id(nalu: &[u8]) -> (u32, u8) {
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

pub fn build_vps(profile: sys::VAProfile, pic: &sys::VAPictureParameterBufferHEVC) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(64);
    // SAFETY: `pic_fields.bits` is the standard bitfield view populated by libva clients.
    let pf = unsafe { pic.pic_fields.bits };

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

    let rbsp = w.finish_rbsp();
    emit_annexb_nalu(&[32 << 1, 0x01], &rbsp)
}

pub fn build_sps(
    profile: sys::VAProfile,
    pic: &sys::VAPictureParameterBufferHEVC,
    display_w: u32,
    display_h: u32,
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(256);
    // SAFETY: `pic_fields.bits` and `slice_parsing_fields.bits` are standard libva bitfield views.
    let (pf, spf) = unsafe { (pic.pic_fields.bits, pic.slice_parsing_fields.bits) };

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

    w.write_bits(0, 4); // sps_video_parameter_set_id
    w.write_bits(0, 3); // sps_max_sub_layers_minus1
    w.write_u1(1); // sps_temporal_id_nesting_flag
    write_profile_tier_level(&mut w, profile_idc, level_idc);

    w.write_ue(0); // sps_seq_parameter_set_id
    let chroma = if pf.chroma_format_idc() == 0 {
        1
    } else {
        pf.chroma_format_idc()
    };
    w.write_ue(chroma);
    if chroma == 3 {
        w.write_u1(pf.separate_colour_plane_flag());
    }
    let cw = u32::from(pic.pic_width_in_luma_samples);
    let ch = u32::from(pic.pic_height_in_luma_samples);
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

    let num_st = if pic.num_short_term_ref_pic_sets > 64 {
        0
    } else {
        u32::from(pic.num_short_term_ref_pic_sets)
    };
    w.write_ue(num_st);
    for i in 0..num_st {
        if i > 0 {
            w.write_u1(0); // inter_ref_pic_set_prediction_flag
        }
        w.write_ue(1); // num_negative_pics
        w.write_ue(0); // num_positive_pics
        w.write_ue(i); // delta_poc_s0_minus1[0]
        w.write_u1(1); // used_by_curr_pic_s0_flag[0]
    }

    w.write_u1(spf.long_term_ref_pics_present_flag());
    if spf.long_term_ref_pics_present_flag() != 0 {
        let num_lt = if pic.num_long_term_ref_pic_sps > 32 {
            0
        } else {
            u32::from(pic.num_long_term_ref_pic_sps)
        };
        w.write_ue(num_lt);
        let poc_bits = u32::from(pic.log2_max_pic_order_cnt_lsb_minus4) + 4;
        for _ in 0..num_lt {
            w.write_bits(0, poc_bits);
            w.write_u1(1);
        }
    }

    w.write_u1(spf.sps_temporal_mvp_enabled_flag());
    w.write_u1(pf.strong_intra_smoothing_enabled_flag());
    w.write_u1(0); // vui_parameters_present_flag
    w.write_u1(0); // sps_extension_present_flag

    let rbsp = w.finish_rbsp();
    emit_annexb_nalu(&[33 << 1, 0x01], &rbsp)
}

pub fn build_pps(pic: &sys::VAPictureParameterBufferHEVC, pps_id: u32) -> Vec<u8> {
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
        let cols = pic.num_tile_columns_minus1;
        let rows = pic.num_tile_rows_minus1;
        w.write_ue(u32::from(cols));
        w.write_ue(u32::from(rows));
        w.write_u1(0); // uniform_spacing_flag = 0 -> explicit sizes
        for i in 0..usize::from(cols).min(19) {
            w.write_ue(u32::from(pic.column_width_minus1[i]));
        }
        for i in 0..usize::from(rows).min(21) {
            w.write_ue(u32::from(pic.row_height_minus1[i]));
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

    let rbsp = w.finish_rbsp();
    emit_annexb_nalu(&[34 << 1, 0x01], &rbsp)
}
