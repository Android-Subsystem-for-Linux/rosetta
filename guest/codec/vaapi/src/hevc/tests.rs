use super::{
    parse_slice_pps_id,
    rps::{
        HevcRefPic, MAX_HEVC_REFS, REF_INVALID, REF_LONG_TERM, REF_LT_CURR, REF_ST_CURR_AFTER,
        REF_ST_CURR_BEFORE, SliceHint, ceil_log2,
    },
    slice::{HevcSliceContext, SliceRewriteError, rewrite_slice_nalu},
    test_parser::parse_rewritten_slice,
    write_profile_tier_level, write_sps_ref_pic_sets_inline_only,
};
use crate::bitstream::{BitReader, BitWriter, emit_annexb_nalu};

pub(super) fn base_ctx(curr_poc: i32, orig_num_st_rps: u8) -> HevcSliceContext {
    HevcSliceContext {
        curr_poc,
        refs: [None; MAX_HEVC_REFS],
        pic_size_in_ctbs_y: HevcSliceContext::pic_size_in_ctbs(1920, 1080, 0, 3),
        chroma_array_type: 1,
        poc_bits: 8,
        orig_num_st_rps,
        orig_num_lt_rps_sps: 0,
        st_rps_bits: 0,
        num_extra_slice_header_bits: 0,
        num_ref_idx_l0_default_active_minus1: 1,
        num_ref_idx_l1_default_active_minus1: 1,
        lists_modification_present: false,
        long_term_ref_pics_present: false,
        sps_temporal_mvp_enabled: true,
        cabac_init_present: false,
        output_flag_present: false,
        dependent_slice_segments_enabled: false,
        separate_colour_plane: false,
        sample_adaptive_offset_enabled: true,
        weighted_pred: false,
        weighted_bipred: false,
        pps_slice_chroma_qp_offsets_present: false,
        deblocking_filter_override_enabled: false,
        pps_disable_deblocking_filter: false,
        pps_loop_filter_across_slices_enabled: true,
        tiles_enabled: false,
        entropy_coding_sync_enabled: false,
        slice_segment_header_extension_present: false,
    }
}

pub(super) fn finish_slice_nalu(
    nut: u8,
    tid_plus1: u8,
    w: BitWriter,
    cabac_ebsp: &[u8],
) -> Vec<u8> {
    let mut nalu = emit_annexb_nalu(&[nut << 1, tid_plus1], &w.finish_rbsp());
    nalu.extend_from_slice(cabac_ebsp);
    nalu
}

pub(super) fn write_simple_sps_rps_slice(
    ctx: &HevcSliceContext,
    nut: u8,
    slice_type: u32,
    sps_idx: u32,
    qp_delta: i32,
    cabac_ebsp: &[u8],
) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(32);
    w.write_u1(1); // first_slice_segment_in_pic_flag
    if (16..=23).contains(&nut) {
        w.write_u1(0); // no_output_of_prior_pics_flag
    }
    w.write_ue(0); // pps_id
    w.write_ue(slice_type);
    let poc_lsb = (ctx.curr_poc as u32) & ((1u32 << ctx.poc_bits) - 1);
    w.write_bits(poc_lsb, ctx.poc_bits);
    w.write_u1(1); // short_term_ref_pic_set_sps_flag = 1
    let idx_bits = ceil_log2(u32::from(ctx.orig_num_st_rps));
    if idx_bits > 0 {
        w.write_bits(sps_idx, idx_bits);
    }
    w.write_u1(1); // slice_temporal_mvp_enabled_flag
    w.write_u1(1); // slice_sao_luma_flag
    w.write_u1(1); // slice_sao_chroma_flag
    if slice_type == 0 || slice_type == 1 {
        w.write_u1(0); // num_ref_idx_active_override_flag
        if slice_type == 0 {
            w.write_u1(0); // mvd_l1_zero_flag
            w.write_u1(1); // collocated_from_l0_flag
        }
        w.write_ue(0); // collocated_ref_idx (default active_minus1 == 1 > 0)
        w.write_ue(0); // five_minus_max_num_merge_cand
    }
    w.write_se(qp_delta);
    w.write_u1(1); // slice_loop_filter_across_slices_enabled_flag
    finish_slice_nalu(nut, 1, w, cabac_ebsp)
}

#[test]
fn parse_hevc_slice_header_pps_id_and_nal_type() {
    let mut w = BitWriter::with_capacity(16);
    w.write_u1(1); // first_slice_segment_in_pic_flag
    w.write_u1(0); // no_output_of_prior_pics_flag (NUT 19 = IDR_W_RADL)
    w.write_ue(7); // slice_pic_parameter_set_id
    let idr = emit_annexb_nalu(&[19 << 1, 0x01], &w.finish_rbsp());
    assert_eq!(parse_slice_pps_id(&idr), (7, 19));

    let mut w2 = BitWriter::with_capacity(16);
    w2.write_u1(1); // first_slice_segment_in_pic_flag
    w2.write_ue(3); // non-IRAP (NUT 1 = TRAIL_R) omits no_output_of_prior_pics_flag
    let trail = emit_annexb_nalu(&[1 << 1, 0x01], &w2.finish_rbsp());
    assert_eq!(parse_slice_pps_id(&trail), (3, 1));

    let mut w3 = BitWriter::with_capacity(16);
    w3.write_u1(1);
    w3.write_ue(99); // > 63 -> clamped to 0
    let oob = emit_annexb_nalu(&[1 << 1, 0x01], &w3.finish_rbsp());
    assert_eq!(parse_slice_pps_id(&oob), (0, 1));
}

#[test]
fn profile_tier_level_emits_exact_96_bits_for_main_and_main10() {
    for (profile_idc, level_idc) in [(1u32, 123u32), (2u32, 153u32)] {
        let mut w = BitWriter::with_capacity(16);
        write_profile_tier_level(&mut w, profile_idc, level_idc);
        let rbsp = w.finish_rbsp();
        assert_eq!(rbsp.len(), 13);
        assert_eq!(rbsp[0], profile_idc as u8);
        assert_eq!(rbsp[11], level_idc as u8);
        assert_eq!(rbsp[12], 0x80);
    }
}

#[test]
fn sps_ref_pic_sets_inline_only_declares_zero_sps_entries() {
    let mut w = BitWriter::with_capacity(16);
    write_sps_ref_pic_sets_inline_only(&mut w, false);
    let rbsp = w.finish_rbsp();
    let mut r = BitReader::new(&rbsp);
    assert_eq!(r.read_ue(), 0); // num_short_term_ref_pic_sets = 0
    assert_eq!(r.read_u1(), 0); // long_term_ref_pics_present_flag = 0

    let mut w2 = BitWriter::with_capacity(16);
    write_sps_ref_pic_sets_inline_only(&mut w2, true);
    let rbsp2 = w2.finish_rbsp();
    let mut r2 = BitReader::new(&rbsp2);
    assert_eq!(r2.read_ue(), 0); // num_short_term_ref_pic_sets = 0
    assert_eq!(r2.read_u1(), 1); // long_term_ref_pics_present_flag = 1
    assert_eq!(r2.read_ue(), 0); // num_long_term_ref_pics_sps = 0
}

#[test]
fn b_pyramid_gop_rewrites_sps_st_rps_to_canonical_dpb_sets() {
    let cabac = [0xab, 0xcd, 0xef, 0x12, 0x34, 0x56];
    let mut ctx = base_ctx(6, 16);
    // Deliberately place refs out of POC order, include an unused StFoll ref, a duplicate slot,
    // and an invalid slot to verify deduplication and canonical sorting.
    ctx.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 0,
        flags: REF_ST_CURR_BEFORE,
    });
    ctx.refs[1] = Some(HevcRefPic {
        pic_order_cnt: 8,
        flags: REF_ST_CURR_AFTER,
    });
    ctx.refs[2] = Some(HevcRefPic {
        pic_order_cnt: 4,
        flags: REF_ST_CURR_BEFORE,
    });
    ctx.refs[3] = Some(HevcRefPic {
        pic_order_cnt: -4,
        flags: 0, // StFoll (kept in DPB, unused by curr pic)
    });
    ctx.refs[4] = Some(HevcRefPic {
        pic_order_cnt: 12,
        flags: 0, // positive StFoll
    });
    ctx.refs[5] = Some(HevcRefPic {
        pic_order_cnt: 4,
        flags: 0, // duplicate POC already marked used -> must stay used, single entry
    });
    ctx.refs[6] = Some(HevcRefPic {
        pic_order_cnt: 99,
        flags: REF_INVALID,
    });

    let orig = write_simple_sps_rps_slice(&ctx, 0, 0, 11, -3, &cabac);
    let mut out = Vec::new();
    assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut out), Ok(true));

    let parsed = parse_rewritten_slice(&out, &ctx);
    assert_eq!(parsed.nal_unit_type, 0);
    assert_eq!(parsed.slice_type, 0);
    assert_eq!(parsed.poc_lsb, 6);
    // H.265 §8.3.2 canonical order: closest negative first (4, 0), closest positive first (8).
    assert_eq!(parsed.poc_st_curr_before, vec![4, 0]);
    assert_eq!(parsed.poc_st_curr_after, vec![8]);
    assert_eq!(parsed.poc_st_foll, vec![-4, 12]);
    assert_eq!(parsed.num_pic_total_curr, 3);
    assert_eq!(parsed.slice_qp_delta, -3);
    assert_eq!(parsed.cabac_tail_ebsp, cabac);
}

#[test]
fn sps_st_rps_index_bit_widths_from_1_to_64() {
    let cabac = [0xde, 0xad, 0xbe, 0xef];
    for (orig_num_st, sps_idx) in [(1u8, 0u32), (2, 1), (3, 2), (16, 13), (64, 63)] {
        let mut ctx = base_ctx(10, orig_num_st);
        ctx.refs[0] = Some(HevcRefPic {
            pic_order_cnt: 9,
            flags: REF_ST_CURR_BEFORE,
        });
        let orig = write_simple_sps_rps_slice(&ctx, 1, 1, sps_idx, 2, &cabac);
        let mut out = Vec::new();
        assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut out), Ok(true));
        let parsed = parse_rewritten_slice(&out, &ctx);
        assert_eq!(parsed.poc_st_curr_before, vec![9]);
        assert_eq!(parsed.slice_qp_delta, 2);
        assert_eq!(parsed.cabac_tail_ebsp, cabac);
    }
}

#[test]
fn inline_st_rps_with_and_without_inter_prediction_and_st_rps_bits() {
    let cabac = [0x42, 0x99, 0x10];
    // Case A: orig_num_st_rps = 8, slice has st_rps_sps_flag = 0 and inter_rps_prediction = 0.
    // Must work both when st_rps_bits = 0 (parsed directly) and when st_rps_bits > 0.
    for provide_st_rps_bits in [false, true] {
        let mut ctx = base_ctx(20, 8);
        ctx.refs[0] = Some(HevcRefPic {
            pic_order_cnt: 18,
            flags: REF_ST_CURR_BEFORE,
        });
        ctx.refs[1] = Some(HevcRefPic {
            pic_order_cnt: 16,
            flags: REF_ST_CURR_BEFORE,
        });

        let mut w = BitWriter::with_capacity(32);
        w.write_u1(1); // first_slice
        w.write_ue(0); // pps_id
        w.write_ue(1); // P slice
        w.write_bits(20, 8); // poc_lsb
        w.write_u1(0); // st_rps_sps_flag = 0
        // Inline st_ref_pic_set(8): inter_pred(0) + num_neg(2) + num_pos(0) + two entries.
        // Bit counts: 1 + 3 + 1 + (3+1) + (3+1) = 13 bits.
        w.write_u1(0); // inter_ref_pic_set_prediction_flag = 0
        w.write_ue(2); // num_negative_pics = 2 (011 -> 3 bits)
        w.write_ue(0); // num_positive_pics = 0 (1 -> 1 bit)
        w.write_ue(1); // delta -2 (010 -> 3 bits)
        w.write_u1(1); // used (1 bit)
        w.write_ue(1); // delta -4 (010 -> 3 bits)
        w.write_u1(1); // used (1 bit)
        w.write_u1(0); // slice_temporal_mvp_enabled_flag
        w.write_u1(0); // sao_luma
        w.write_u1(0); // sao_chroma
        w.write_u1(0); // num_ref_idx_active_override
        w.write_ue(1); // five_minus_max_num_merge_cand
        w.write_se(-5); // slice_qp_delta
        w.write_u1(0); // loop_filter_across_slices
        let orig = finish_slice_nalu(1, 1, w, &cabac);

        if provide_st_rps_bits {
            ctx.st_rps_bits = 13;
        }
        let mut out = Vec::new();
        assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut out), Ok(true));
        let parsed = parse_rewritten_slice(&out, &ctx);
        assert_eq!(parsed.poc_st_curr_before, vec![18, 16]);
        assert_eq!(parsed.slice_qp_delta, -5);
        assert_eq!(parsed.cabac_tail_ebsp, cabac);
    }

    // Case B: inter_ref_pic_set_prediction_flag = 1 succeeds via `st_rps_bits` and fails cleanly
    // with `UnsupportedInterRpsPrediction` when `st_rps_bits == 0`.
    let mut ctx = base_ctx(24, 4);
    ctx.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 20,
        flags: REF_ST_CURR_BEFORE,
    });
    let mut w = BitWriter::with_capacity(32);
    w.write_u1(1);
    w.write_ue(0);
    w.write_ue(1);
    w.write_bits(24, 8);
    w.write_u1(0); // st_rps_sps_flag = 0
    // Arbitrary 11-bit inter-predicted st_ref_pic_set(4) payload starting with inter_pred = 1.
    w.write_u1(1);
    w.write_bits(0b10_1011_0110, 10);
    w.write_u1(0); // slice_temporal_mvp
    w.write_u1(0); // sao_luma
    w.write_u1(0); // sao_chroma
    w.write_u1(0); // override
    w.write_ue(0); // five_minus_max_num_merge_cand
    w.write_se(4); // slice_qp_delta
    w.write_u1(1); // loop_filter_across_slices
    let orig = finish_slice_nalu(1, 1, w, &cabac);

    let mut err_out = Vec::new();
    assert_eq!(
        rewrite_slice_nalu(&orig, &ctx, None, &mut err_out),
        Err(SliceRewriteError::UnsupportedInterRpsPrediction)
    );

    ctx.st_rps_bits = 11;
    let mut ok_out = Vec::new();
    assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut ok_out), Ok(true));
    let parsed = parse_rewritten_slice(&ok_out, &ctx);
    assert_eq!(parsed.poc_st_curr_before, vec![20]);
    assert_eq!(parsed.slice_qp_delta, 4);
    assert_eq!(parsed.cabac_tail_ebsp, cabac);
}

#[test]
fn long_term_rps_handles_inline_passthrough_and_sps_lt_with_msb_collision() {
    let cabac = [0x11, 0x22, 0x33, 0x44];

    // Part 1: orig_num_lt_rps_sps == 0 (inline LT entries copied verbatim alongside ST rewrite).
    let mut ctx1 = base_ctx(300, 4);
    ctx1.long_term_ref_pics_present = true;
    ctx1.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 298,
        flags: REF_ST_CURR_BEFORE,
    });
    ctx1.refs[1] = Some(HevcRefPic {
        pic_order_cnt: 44, // MSB cycle 1, LSB 44 (300 = 256 + 44!)
        flags: REF_LONG_TERM | REF_LT_CURR,
    });
    let mut w = BitWriter::with_capacity(32);
    w.write_u1(1);
    w.write_ue(0);
    w.write_ue(1); // P slice
    w.write_bits(44, 8); // curr poc_lsb = 44
    w.write_u1(1); // st_rps_sps_flag = 1
    w.write_bits(2, 2); // st_rps_idx
    w.write_ue(1); // num_long_term_pics = 1
    w.write_bits(44, 8); // poc_lsb_lt
    w.write_u1(1); // used_by_curr_pic_lt_flag
    w.write_u1(1); // delta_poc_msb_present_flag
    w.write_ue(1); // delta_poc_msb_cycle_lt = 1 -> POC 44
    w.write_u1(0); // slice_temporal_mvp
    w.write_u1(0); // sao_luma
    w.write_u1(0); // sao_chroma
    w.write_u1(0); // override
    w.write_ue(0); // merge_cand
    w.write_se(0); // qp_delta
    w.write_u1(1); // loop_filter_across_slices
    let orig1 = finish_slice_nalu(1, 1, w, &cabac);

    let mut out1 = Vec::new();
    assert_eq!(rewrite_slice_nalu(&orig1, &ctx1, None, &mut out1), Ok(true));
    let p1 = parse_rewritten_slice(&out1, &ctx1);
    assert_eq!(p1.poc_st_curr_before, vec![298]);
    assert_eq!(p1.poc_lt_curr, vec![(44, Some(44))]);
    assert_eq!(p1.num_pic_total_curr, 2);
    assert_eq!(p1.cabac_tail_ebsp, cabac);

    // Part 2: orig_num_lt_rps_sps == 4 with BOTH SPS LT entry and two colliding inline LT entries
    // sharing LSB = 16 across different MSB epochs (`curr_poc = 528 = 2*256 + 16`).
    let mut ctx2 = base_ctx(528, 4);
    ctx2.long_term_ref_pics_present = true;
    ctx2.orig_num_lt_rps_sps = 4;
    ctx2.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 526,
        flags: REF_ST_CURR_BEFORE,
    });
    // Inline LT #2 (cycle 2 -> POC 16) placed BEFORE inline LT #1 (cycle 1 -> POC 272) in DPB.
    ctx2.refs[1] = Some(HevcRefPic {
        pic_order_cnt: 16,
        flags: REF_LONG_TERM | REF_LT_CURR,
    });
    ctx2.refs[2] = Some(HevcRefPic {
        pic_order_cnt: 272,
        flags: REF_LONG_TERM | REF_LT_CURR,
    });
    // SPS LT entry (POC 512, LSB 0, cycle 0, used=1).
    ctx2.refs[3] = Some(HevcRefPic {
        pic_order_cnt: 512,
        flags: REF_LONG_TERM | REF_LT_CURR,
    });
    // SPS LT entry (POC 260, LSB 4, cycle 1, unused -> LtFoll).
    ctx2.refs[4] = Some(HevcRefPic {
        pic_order_cnt: 260,
        flags: REF_LONG_TERM,
    });
    let mut hint = SliceHint {
        ref_pic_list: [[0xff; MAX_HEVC_REFS]; 2],
    };
    hint.ref_pic_list[0][0] = 0; // ST 526
    hint.ref_pic_list[0][1] = 3; // SPS LT 512
    hint.ref_pic_list[0][2] = 2; // inline LT 272
    hint.ref_pic_list[0][3] = 1; // inline LT 16

    let mut w2 = BitWriter::with_capacity(64);
    w2.write_u1(1);
    w2.write_ue(0);
    w2.write_ue(1); // P slice
    w2.write_bits(16, 8); // curr poc_lsb = 16
    w2.write_u1(1); // st_rps_sps_flag
    w2.write_bits(0, 2); // st_rps_idx
    w2.write_ue(2); // num_long_term_sps = 2
    w2.write_ue(2); // num_long_term_pics = 2
    // SPS LT #0 (lt_idx_sps = 1, msb_present = 0)
    w2.write_bits(1, 2);
    w2.write_u1(0);
    // SPS LT #1 (lt_idx_sps = 3, msb_present = 1, delta = 1)
    w2.write_bits(3, 2);
    w2.write_u1(1);
    w2.write_ue(1);
    // Inline LT #0 (POC 272: lsb=16, used=1, msb_present=1, delta=1 -> cycle 1)
    w2.write_bits(16, 8);
    w2.write_u1(1);
    w2.write_u1(1);
    w2.write_ue(1);
    // Inline LT #1 (POC 16: lsb=16, used=1, msb_present=1, delta=1 -> cumulative cycle 2)
    w2.write_bits(16, 8);
    w2.write_u1(1);
    w2.write_u1(1);
    w2.write_ue(1);
    w2.write_u1(0); // slice_temporal_mvp
    w2.write_u1(0); // sao_luma
    w2.write_u1(0); // sao_chroma
    w2.write_u1(0); // override
    w2.write_ue(0); // merge_cand
    w2.write_se(1); // qp_delta
    w2.write_u1(1); // loop_filter_across_slices
    let orig2 = finish_slice_nalu(1, 1, w2, &cabac);

    let mut out2 = Vec::new();
    assert_eq!(
        rewrite_slice_nalu(&orig2, &ctx2, Some(&hint), &mut out2),
        Ok(true)
    );
    let p2 = parse_rewritten_slice(&out2, &ctx2);
    // SPS LT (512) first, then inline LT in exact original order (272 then 16)!
    assert_eq!(
        p2.poc_lt_curr,
        vec![(0, Some(512)), (16, Some(272)), (16, Some(16))]
    );
    assert_eq!(p2.poc_lt_foll, vec![(4, Some(260))]);
    assert_eq!(p2.num_pic_total_curr, 4);
    assert_eq!(p2.cabac_tail_ebsp, cabac);
}
