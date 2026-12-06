/* Deterministic HEVC (H.265) Annex-B VPS/SPS/PPS packer for VA-API VLD. */
#include "bitstream.h"
#include "codec_pack.h"

#include <string.h>

static void hevc_write_profile_tier_level(asl_bs_writer *w, uint8_t profile_idc, uint8_t level_idc) {
    asl_bs_write_bits(w, 0, 2);           /* general_profile_space */
    asl_bs_write_u1(w, 0);                /* general_tier_flag */
    asl_bs_write_bits(w, profile_idc, 5); /* general_profile_idc (1=Main, 2=Main10) */
    for (int i = 0; i < 32; i++) {
        asl_bs_write_u1(w, (i == (int)profile_idc) ? 1u : 0u);
    }
    asl_bs_write_u1(w, 1); /* general_progressive_source_flag */
    asl_bs_write_u1(w, 0); /* general_interlaced_source_flag */
    asl_bs_write_u1(w, 0); /* general_non_packed_constraint_flag */
    asl_bs_write_u1(w, 1); /* general_frame_only_constraint_flag */
    asl_bs_write_bits(w, 0, 22);
    asl_bs_write_bits(w, 0, 22);          /* 44 reserved zero bits */
    asl_bs_write_bits(w, level_idc, 8);   /* general_level_idc */
}

uint32_t asl_hevc_parse_slice_pps_id(const uint8_t *nalu, size_t len, uint8_t *out_nal_type) {
    size_t skip = asl_skip_start_code(nalu, len);
    if (skip + 3 > len) {
        if (out_nal_type) {
            *out_nal_type = 0;
        }
        return 0;
    }
    uint8_t nut = (nalu[skip] >> 1u) & 0x3fu;
    if (out_nal_type) {
        *out_nal_type = nut;
    }
    asl_bs_reader r;
    asl_bsr_init(&r, nalu + skip + 2, len - skip - 2);
    (void)asl_bsr_read_u1(&r); /* first_slice_segment_in_pic_flag */
    if (nut >= 16 && nut <= 23) {
        (void)asl_bsr_read_u1(&r); /* no_output_of_prior_pics_flag */
    }
    uint32_t pps_id = asl_bsr_read_ue(&r);
    return pps_id > 63 ? 0 : pps_id;
}

size_t asl_hevc_build_vps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferHEVC *pic
) {
    uint8_t rbsp[128];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));

    uint8_t profile_idc = (profile == VAProfileHEVCMain10 || pic->bit_depth_luma_minus8 > 0) ? 2 : 1;
    uint8_t level_idc = (pic->pic_width_in_luma_samples > 1920u || pic->pic_height_in_luma_samples > 1080u) ? 153 : 123;

    asl_bs_write_bits(&w, 0, 4);    /* vps_video_parameter_set_id */
    asl_bs_write_u1(&w, 1);         /* vps_base_layer_internal_flag */
    asl_bs_write_u1(&w, 1);         /* vps_base_layer_available_flag */
    asl_bs_write_bits(&w, 0, 6);    /* vps_max_layers_minus1 */
    asl_bs_write_bits(&w, 0, 3);    /* vps_max_sub_layers_minus1 */
    asl_bs_write_u1(&w, 1);         /* vps_temporal_id_nesting_flag */
    asl_bs_write_bits(&w, 0xffff, 16);
    hevc_write_profile_tier_level(&w, profile_idc, level_idc);

    asl_bs_write_u1(&w, 1); /* vps_sub_layer_ordering_info_present_flag */
    uint32_t max_dpb = pic->sps_max_dec_pic_buffering_minus1;
    uint32_t max_reorder = pic->pic_fields.bits.NoPicReorderingFlag ? 0u : max_dpb;
    asl_bs_write_ue(&w, max_dpb);
    asl_bs_write_ue(&w, max_reorder);
    asl_bs_write_ue(&w, 0); /* vps_max_latency_increase_plus1 */
    asl_bs_write_bits(&w, 0, 6); /* vps_max_layer_id */
    asl_bs_write_ue(&w, 0);      /* vps_num_layer_sets_minus1 */
    asl_bs_write_u1(&w, 0);      /* vps_timing_info_present_flag */
    asl_bs_write_u1(&w, 0);      /* vps_extension_flag */

    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    if (rbsp_len == 0) {
        return 0;
    }
    uint8_t hdr[2] = {(uint8_t)(32u << 1u), 0x01}; /* NAL type 32 = VPS */
    return asl_emit_annexb_nalu(out, out_cap, hdr, 2, rbsp, rbsp_len);
}

size_t asl_hevc_build_sps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferHEVC *pic,
    uint32_t display_w,
    uint32_t display_h
) {
    uint8_t rbsp[512];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));

    uint8_t profile_idc = (profile == VAProfileHEVCMain10 || pic->bit_depth_luma_minus8 > 0) ? 2 : 1;
    uint8_t level_idc = (pic->pic_width_in_luma_samples > 1920u || pic->pic_height_in_luma_samples > 1080u) ? 153 : 123;

    asl_bs_write_bits(&w, 0, 4); /* sps_video_parameter_set_id */
    asl_bs_write_bits(&w, 0, 3); /* sps_max_sub_layers_minus1 */
    asl_bs_write_u1(&w, 1);      /* sps_temporal_id_nesting_flag */
    hevc_write_profile_tier_level(&w, profile_idc, level_idc);

    asl_bs_write_ue(&w, 0); /* sps_seq_parameter_set_id */
    uint32_t chroma = pic->pic_fields.bits.chroma_format_idc;
    if (chroma == 0) {
        chroma = 1;
    }
    asl_bs_write_ue(&w, chroma);
    if (chroma == 3) {
        asl_bs_write_u1(&w, pic->pic_fields.bits.separate_colour_plane_flag);
    }
    asl_bs_write_ue(&w, pic->pic_width_in_luma_samples);
    asl_bs_write_ue(&w, pic->pic_height_in_luma_samples);

    uint32_t cw = pic->pic_width_in_luma_samples;
    uint32_t ch = pic->pic_height_in_luma_samples;
    bool crop = (display_w > 0 && display_w < cw) || (display_h > 0 && display_h < ch);
    asl_bs_write_u1(&w, crop ? 1u : 0u);
    if (crop) {
        uint32_t sub_x = (chroma == 1 || chroma == 2) ? 2u : 1u;
        uint32_t sub_y = (chroma == 1) ? 2u : 1u;
        asl_bs_write_ue(&w, 0);
        asl_bs_write_ue(&w, (display_w > 0 && display_w < cw) ? (cw - display_w) / sub_x : 0u);
        asl_bs_write_ue(&w, 0);
        asl_bs_write_ue(&w, (display_h > 0 && display_h < ch) ? (ch - display_h) / sub_y : 0u);
    }

    asl_bs_write_ue(&w, pic->bit_depth_luma_minus8);
    asl_bs_write_ue(&w, pic->bit_depth_chroma_minus8);
    asl_bs_write_ue(&w, pic->log2_max_pic_order_cnt_lsb_minus4);
    asl_bs_write_u1(&w, 1); /* sps_sub_layer_ordering_info_present_flag */
    uint32_t max_dpb = pic->sps_max_dec_pic_buffering_minus1;
    uint32_t max_reorder = pic->pic_fields.bits.NoPicReorderingFlag ? 0u : max_dpb;
    asl_bs_write_ue(&w, max_dpb);
    asl_bs_write_ue(&w, max_reorder);
    asl_bs_write_ue(&w, 0);

    asl_bs_write_ue(&w, pic->log2_min_luma_coding_block_size_minus3);
    asl_bs_write_ue(&w, pic->log2_diff_max_min_luma_coding_block_size);
    asl_bs_write_ue(&w, pic->log2_min_transform_block_size_minus2);
    asl_bs_write_ue(&w, pic->log2_diff_max_min_transform_block_size);
    asl_bs_write_ue(&w, pic->max_transform_hierarchy_depth_inter);
    asl_bs_write_ue(&w, pic->max_transform_hierarchy_depth_intra);

    asl_bs_write_u1(&w, pic->pic_fields.bits.scaling_list_enabled_flag);
    if (pic->pic_fields.bits.scaling_list_enabled_flag) {
        asl_bs_write_u1(&w, 0); /* sps_scaling_list_data_present_flag */
    }
    asl_bs_write_u1(&w, pic->pic_fields.bits.amp_enabled_flag);
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.sample_adaptive_offset_enabled_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.pcm_enabled_flag);
    if (pic->pic_fields.bits.pcm_enabled_flag) {
        asl_bs_write_bits(&w, pic->pcm_sample_bit_depth_luma_minus1, 4);
        asl_bs_write_bits(&w, pic->pcm_sample_bit_depth_chroma_minus1, 4);
        asl_bs_write_ue(&w, pic->log2_min_pcm_luma_coding_block_size_minus3);
        asl_bs_write_ue(&w, pic->log2_diff_max_min_pcm_luma_coding_block_size);
        asl_bs_write_u1(&w, pic->pic_fields.bits.pcm_loop_filter_disabled_flag);
    }

    uint32_t num_st = pic->num_short_term_ref_pic_sets;
    if (num_st > 64) {
        num_st = 0;
    }
    asl_bs_write_ue(&w, num_st);
    for (uint32_t i = 0; i < num_st; i++) {
        if (i > 0) {
            asl_bs_write_u1(&w, 0); /* inter_ref_pic_set_prediction_flag */
        }
        /* Minimal placeholder STRPS entries matching count so slice header st_rps_idx bits align. */
        asl_bs_write_ue(&w, 1); /* num_negative_pics */
        asl_bs_write_ue(&w, 0); /* num_positive_pics */
        asl_bs_write_ue(&w, i); /* delta_poc_s0_minus1[0] */
        asl_bs_write_u1(&w, 1); /* used_by_curr_pic_s0_flag[0] */
    }

    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.long_term_ref_pics_present_flag);
    if (pic->slice_parsing_fields.bits.long_term_ref_pics_present_flag) {
        uint32_t num_lt = pic->num_long_term_ref_pic_sps;
        if (num_lt > 32) {
            num_lt = 0;
        }
        asl_bs_write_ue(&w, num_lt);
        unsigned poc_bits = pic->log2_max_pic_order_cnt_lsb_minus4 + 4u;
        for (uint32_t i = 0; i < num_lt; i++) {
            asl_bs_write_bits(&w, 0, poc_bits);
            asl_bs_write_u1(&w, 1);
        }
    }

    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.sps_temporal_mvp_enabled_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.strong_intra_smoothing_enabled_flag);
    asl_bs_write_u1(&w, 0); /* vui_parameters_present_flag */
    asl_bs_write_u1(&w, 0); /* sps_extension_present_flag */

    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    if (rbsp_len == 0) {
        return 0;
    }
    uint8_t hdr[2] = {(uint8_t)(33u << 1u), 0x01}; /* NAL type 33 = SPS */
    return asl_emit_annexb_nalu(out, out_cap, hdr, 2, rbsp, rbsp_len);
}

size_t asl_hevc_build_pps(
    uint8_t *out,
    size_t out_cap,
    const VAPictureParameterBufferHEVC *pic,
    uint32_t pps_id
) {
    uint8_t rbsp[256];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));

    asl_bs_write_ue(&w, pps_id);
    asl_bs_write_ue(&w, 0); /* pps_seq_parameter_set_id */
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.dependent_slice_segments_enabled_flag);
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.output_flag_present_flag);
    asl_bs_write_bits(&w, pic->num_extra_slice_header_bits, 3);
    asl_bs_write_u1(&w, pic->pic_fields.bits.sign_data_hiding_enabled_flag);
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.cabac_init_present_flag);
    asl_bs_write_ue(&w, pic->num_ref_idx_l0_default_active_minus1);
    asl_bs_write_ue(&w, pic->num_ref_idx_l1_default_active_minus1);
    asl_bs_write_se(&w, pic->init_qp_minus26);
    asl_bs_write_u1(&w, pic->pic_fields.bits.constrained_intra_pred_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.transform_skip_enabled_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.cu_qp_delta_enabled_flag);
    if (pic->pic_fields.bits.cu_qp_delta_enabled_flag) {
        asl_bs_write_ue(&w, pic->diff_cu_qp_delta_depth);
    }
    asl_bs_write_se(&w, pic->pps_cb_qp_offset);
    asl_bs_write_se(&w, pic->pps_cr_qp_offset);
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.pps_slice_chroma_qp_offsets_present_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.weighted_pred_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.weighted_bipred_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.transquant_bypass_enabled_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.tiles_enabled_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.entropy_coding_sync_enabled_flag);
    if (pic->pic_fields.bits.tiles_enabled_flag) {
        uint8_t cols = pic->num_tile_columns_minus1;
        uint8_t rows = pic->num_tile_rows_minus1;
        asl_bs_write_ue(&w, cols);
        asl_bs_write_ue(&w, rows);
        asl_bs_write_u1(&w, 0); /* uniform_spacing_flag = 0 -> explicit sizes */
        for (uint8_t i = 0; i < cols && i < 19; i++) {
            asl_bs_write_ue(&w, pic->column_width_minus1[i]);
        }
        for (uint8_t i = 0; i < rows && i < 21; i++) {
            asl_bs_write_ue(&w, pic->row_height_minus1[i]);
        }
        asl_bs_write_u1(&w, pic->pic_fields.bits.loop_filter_across_tiles_enabled_flag);
    }
    asl_bs_write_u1(&w, pic->pic_fields.bits.pps_loop_filter_across_slices_enabled_flag);
    bool deblock_ctrl =
        pic->slice_parsing_fields.bits.deblocking_filter_override_enabled_flag ||
        pic->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag ||
        pic->pps_beta_offset_div2 != 0 ||
        pic->pps_tc_offset_div2 != 0;
    asl_bs_write_u1(&w, deblock_ctrl ? 1u : 0u);
    if (deblock_ctrl) {
        asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.deblocking_filter_override_enabled_flag);
        asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag);
        if (!pic->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag) {
            asl_bs_write_se(&w, pic->pps_beta_offset_div2);
            asl_bs_write_se(&w, pic->pps_tc_offset_div2);
        }
    }
    asl_bs_write_u1(&w, 0); /* pps_scaling_list_data_present_flag */
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.lists_modification_present_flag);
    asl_bs_write_ue(&w, pic->log2_parallel_merge_level_minus2);
    asl_bs_write_u1(&w, pic->slice_parsing_fields.bits.slice_segment_header_extension_present_flag);
    asl_bs_write_u1(&w, 0); /* pps_extension_present_flag */

    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    if (rbsp_len == 0) {
        return 0;
    }
    uint8_t hdr[2] = {(uint8_t)(34u << 1u), 0x01}; /* NAL type 34 = PPS */
    return asl_emit_annexb_nalu(out, out_cap, hdr, 2, rbsp, rbsp_len);
}
