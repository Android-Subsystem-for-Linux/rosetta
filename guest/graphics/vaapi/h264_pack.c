/* Deterministic H.264 Annex-B SPS/PPS + slice bitstream packer for VA-API VLD. */
#include "bitstream.h"
#include "codec_pack.h"

#include <string.h>

static const uint8_t kZigZag4x4[16] = {
    0,  1,  4,  8,  5,  2,  3,  6,
    9,  12, 13, 10, 7,  11, 14, 15,
};

static const uint8_t kZigZag8x8[64] = {
    0,  1,  8,  16, 9,  2,  3,  10,
    17, 24, 32, 25, 18, 11, 4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13, 6,  7,  14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
};

static bool h264_has_custom_iq(const VAIQMatrixBufferH264 *iq, bool has_8x8) {
    if (!iq) {
        return false;
    }
    for (int i = 0; i < 6; i++) {
        for (int j = 0; j < 16; j++) {
            if (iq->ScalingList4x4[i][j] != 16) {
                return true;
            }
        }
    }
    if (has_8x8) {
        for (int i = 0; i < 2; i++) {
            for (int j = 0; j < 64; j++) {
                if (iq->ScalingList8x8[i][j] != 16) {
                    return true;
                }
            }
        }
    }
    return false;
}

static void h264_write_scaling_list(
    asl_bs_writer *w,
    const uint8_t *raster,
    const uint8_t *zigzag,
    int count
) {
    int last_scale = 8;
    for (int i = 0; i < count; i++) {
        int next_scale = raster[zigzag[i]];
        if (next_scale == 0) {
            next_scale = 16;
        }
        int delta = next_scale - last_scale;
        if (delta > 127) {
            delta -= 256;
        } else if (delta < -128) {
            delta += 256;
        }
        asl_bs_write_se(w, delta);
        last_scale = next_scale;
    }
}

uint32_t asl_h264_parse_slice_pps_id(const uint8_t *nalu, size_t len, uint8_t *out_nal_type) {
    size_t skip = asl_skip_start_code(nalu, len);
    if (skip + 2 > len) {
        if (out_nal_type) {
            *out_nal_type = 0;
        }
        return 0;
    }
    if (out_nal_type) {
        *out_nal_type = nalu[skip] & 0x1fu;
    }
    asl_bs_reader r;
    asl_bsr_init(&r, nalu + skip + 1, len - skip - 1);
    (void)asl_bsr_read_ue(&r); /* first_mb_in_slice */
    (void)asl_bsr_read_ue(&r); /* slice_type */
    uint32_t pps_id = asl_bsr_read_ue(&r);
    return pps_id > 255 ? 0 : pps_id;
}

size_t asl_h264_build_sps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferH264 *pic,
    uint32_t display_w,
    uint32_t display_h
) {
    uint8_t rbsp[256];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));

    uint8_t profile_idc = 100;
    uint8_t constraint = 0;
    if (profile == VAProfileH264ConstrainedBaseline) {
        profile_idc = 66;
        constraint = 0xc0; /* constraint_set0_flag | constraint_set1_flag */
    } else if (profile == VAProfileH264Baseline) {
        profile_idc = 66;
        constraint = 0x80;
    } else if (profile == VAProfileH264Main) {
        profile_idc = 77;
        constraint = 0x40;
    }

    uint32_t mb_w = (uint32_t)pic->picture_width_in_mbs_minus1 + 1u;
    uint32_t mb_h = (uint32_t)pic->picture_height_in_mbs_minus1 + 1u;
    uint8_t level_idc = 41;
    if (mb_w * 16u > 1920u || mb_h * 16u > 1088u) {
        level_idc = 51;
    }
    if (mb_w * 16u > 3840u || mb_h * 16u > 2160u) {
        level_idc = 52;
    }

    asl_bs_write_bits(&w, profile_idc, 8);
    asl_bs_write_bits(&w, constraint, 8);
    asl_bs_write_bits(&w, level_idc, 8);
    asl_bs_write_ue(&w, 0); /* seq_parameter_set_id */

    if (profile_idc == 100) {
        uint32_t chroma = pic->seq_fields.bits.chroma_format_idc;
        if (chroma == 0) {
            chroma = 1;
        }
        asl_bs_write_ue(&w, chroma);
        if (chroma == 3) {
            asl_bs_write_u1(&w, pic->seq_fields.bits.residual_colour_transform_flag);
        }
        asl_bs_write_ue(&w, pic->bit_depth_luma_minus8);
        asl_bs_write_ue(&w, pic->bit_depth_chroma_minus8);
        asl_bs_write_u1(&w, 0); /* qpprime_y_zero_transform_bypass_flag */
        asl_bs_write_u1(&w, 0); /* seq_scaling_matrix_present_flag */
    }

    asl_bs_write_ue(&w, pic->seq_fields.bits.log2_max_frame_num_minus4);
    uint32_t poc_type = pic->seq_fields.bits.pic_order_cnt_type;
    asl_bs_write_ue(&w, poc_type);
    if (poc_type == 0) {
        asl_bs_write_ue(&w, pic->seq_fields.bits.log2_max_pic_order_cnt_lsb_minus4);
    } else if (poc_type == 1) {
        asl_bs_write_u1(&w, pic->seq_fields.bits.delta_pic_order_always_zero_flag);
        asl_bs_write_se(&w, 0);
        asl_bs_write_se(&w, 0);
        asl_bs_write_ue(&w, 0);
    }

    asl_bs_write_ue(&w, pic->num_ref_frames);
    asl_bs_write_u1(&w, pic->seq_fields.bits.gaps_in_frame_num_value_allowed_flag);
    asl_bs_write_ue(&w, pic->picture_width_in_mbs_minus1);

    uint32_t frame_mbs_only = pic->seq_fields.bits.frame_mbs_only_flag;
    uint32_t height_in_map_units_minus1 =
        frame_mbs_only ? pic->picture_height_in_mbs_minus1 : ((mb_h / 2u) > 0 ? (mb_h / 2u - 1u) : 0u);
    asl_bs_write_ue(&w, height_in_map_units_minus1);
    asl_bs_write_u1(&w, frame_mbs_only);
    if (!frame_mbs_only) {
        asl_bs_write_u1(&w, pic->seq_fields.bits.mb_adaptive_frame_field_flag);
    }
    asl_bs_write_u1(&w, pic->seq_fields.bits.direct_8x8_inference_flag);

    uint32_t coded_w = mb_w * 16u;
    uint32_t coded_h = mb_h * 16u;
    uint32_t crop_unit_y = frame_mbs_only ? 2u : 4u;
    bool need_crop = (display_w > 0 && display_w < coded_w) || (display_h > 0 && display_h < coded_h);
    asl_bs_write_u1(&w, need_crop ? 1u : 0u);
    if (need_crop) {
        uint32_t crop_r = (display_w > 0 && display_w < coded_w) ? (coded_w - display_w) / 2u : 0u;
        uint32_t crop_b =
            (display_h > 0 && display_h < coded_h) ? (coded_h - display_h) / crop_unit_y : 0u;
        asl_bs_write_ue(&w, 0);
        asl_bs_write_ue(&w, crop_r);
        asl_bs_write_ue(&w, 0);
        asl_bs_write_ue(&w, crop_b);
    }

    /* Emit VUI bitstream_restriction so hardware decoders do not default to 16-frame DPB reorder delay. */
    uint32_t max_reorder =
        (profile == VAProfileH264ConstrainedBaseline || profile == VAProfileH264Baseline ||
         pic->num_ref_frames <= 1u)
            ? 0u
            : 2u;
    uint32_t max_dpb = pic->num_ref_frames > max_reorder ? pic->num_ref_frames : max_reorder;
    asl_bs_write_u1(&w, 1); /* vui_parameters_present_flag */
    asl_bs_write_u1(&w, 0); /* aspect_ratio_info_present_flag */
    asl_bs_write_u1(&w, 0); /* overscan_info_present_flag */
    asl_bs_write_u1(&w, 0); /* video_signal_type_present_flag */
    asl_bs_write_u1(&w, 0); /* chroma_loc_info_present_flag */
    asl_bs_write_u1(&w, 0); /* timing_info_present_flag */
    asl_bs_write_u1(&w, 0); /* nal_hrd_parameters_present_flag */
    asl_bs_write_u1(&w, 0); /* vcl_hrd_parameters_present_flag */
    asl_bs_write_u1(&w, 0); /* pic_struct_present_flag */
    asl_bs_write_u1(&w, 1); /* bitstream_restriction_flag */
    asl_bs_write_u1(&w, 1); /* motion_vectors_over_pic_boundaries_flag */
    asl_bs_write_ue(&w, 0); /* max_bytes_per_pic_denom */
    asl_bs_write_ue(&w, 0); /* max_bits_per_mb_denom */
    asl_bs_write_ue(&w, 11); /* log2_max_mv_length_horizontal */
    asl_bs_write_ue(&w, 11); /* log2_max_mv_length_vertical */
    asl_bs_write_ue(&w, max_reorder); /* max_num_reorder_frames */
    asl_bs_write_ue(&w, max_dpb); /* max_dec_frame_buffering */
    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    if (rbsp_len == 0) {
        return 0;
    }
    uint8_t nal_hdr = 0x67; /* nal_ref_idc=3, nal_unit_type=7 (SPS) */
    return asl_emit_annexb_nalu(out, out_cap, &nal_hdr, 1, rbsp, rbsp_len);
}

size_t asl_h264_build_pps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferH264 *pic,
    const VAIQMatrixBufferH264 *iq,
    uint32_t pps_id,
    uint8_t default_l0_minus1,
    uint8_t default_l1_minus1
) {
    uint8_t rbsp[512];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));

    asl_bs_write_ue(&w, pps_id);
    asl_bs_write_ue(&w, 0); /* seq_parameter_set_id */
    asl_bs_write_u1(&w, pic->pic_fields.bits.entropy_coding_mode_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.pic_order_present_flag);
    asl_bs_write_ue(&w, 0); /* num_slice_groups_minus1 */
    asl_bs_write_ue(&w, default_l0_minus1);
    asl_bs_write_ue(&w, default_l1_minus1);
    asl_bs_write_u1(&w, pic->pic_fields.bits.weighted_pred_flag);
    asl_bs_write_bits(&w, pic->pic_fields.bits.weighted_bipred_idc, 2);
    asl_bs_write_se(&w, pic->pic_init_qp_minus26);
    asl_bs_write_se(&w, pic->pic_init_qs_minus26);
    asl_bs_write_se(&w, pic->chroma_qp_index_offset);
    asl_bs_write_u1(&w, pic->pic_fields.bits.deblocking_filter_control_present_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.constrained_intra_pred_flag);
    asl_bs_write_u1(&w, pic->pic_fields.bits.redundant_pic_cnt_present_flag);

    bool t8x8 = pic->pic_fields.bits.transform_8x8_mode_flag != 0;
    bool custom_iq = h264_has_custom_iq(iq, t8x8);
    bool diff_chroma_qp = pic->second_chroma_qp_index_offset != pic->chroma_qp_index_offset;
    if (profile == VAProfileH264High || t8x8 || custom_iq || diff_chroma_qp) {
        asl_bs_write_u1(&w, t8x8 ? 1u : 0u);
        asl_bs_write_u1(&w, custom_iq ? 1u : 0u);
        if (custom_iq) {
            for (int i = 0; i < 6; i++) {
                asl_bs_write_u1(&w, 1);
                h264_write_scaling_list(&w, iq->ScalingList4x4[i], kZigZag4x4, 16);
            }
            if (t8x8) {
                for (int i = 0; i < 2; i++) {
                    asl_bs_write_u1(&w, 1);
                    h264_write_scaling_list(&w, iq->ScalingList8x8[i], kZigZag8x8, 64);
                }
            }
        }
        asl_bs_write_se(&w, pic->second_chroma_qp_index_offset);
    }

    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    if (rbsp_len == 0) {
        return 0;
    }
    uint8_t nal_hdr = 0x68; /* nal_ref_idc=3, nal_unit_type=8 (PPS) */
    return asl_emit_annexb_nalu(out, out_cap, &nal_hdr, 1, rbsp, rbsp_len);
}
