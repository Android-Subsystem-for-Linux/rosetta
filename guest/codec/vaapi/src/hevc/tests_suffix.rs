use super::{
    rps::{HevcRefPic, REF_ST_CURR_AFTER, REF_ST_CURR_BEFORE, ceil_log2},
    slice::{SliceRewriteError, rewrite_annexb_slices, rewrite_slice_nalu},
    test_parser::{assert_valid_ebsp, parse_rewritten_slice},
    tests::{base_ctx, finish_slice_nalu, write_simple_sps_rps_slice},
};
use crate::bitstream::{BitWriter, emit_annexb_nalu, emit_annexb_nalu_into};

#[test]
fn full_complex_slice_header_suffix_preserves_every_field() {
    let cabac = [0xfe, 0xdc, 0xba, 0x98, 0x76];
    for (chroma_array_type, separate_plane, override_deblock) in
        [(1u8, false, true), (0u8, true, false)]
    {
        let mut ctx = base_ctx(12, 8);
        ctx.chroma_array_type = chroma_array_type;
        ctx.separate_colour_plane = separate_plane;
        ctx.num_extra_slice_header_bits = 5;
        ctx.output_flag_present = true;
        ctx.lists_modification_present = true;
        ctx.cabac_init_present = true;
        ctx.weighted_pred = true;
        ctx.weighted_bipred = true;
        ctx.pps_slice_chroma_qp_offsets_present = true;
        ctx.deblocking_filter_override_enabled = true;
        ctx.pps_disable_deblocking_filter = !override_deblock;
        ctx.tiles_enabled = true;
        ctx.entropy_coding_sync_enabled = true;
        ctx.slice_segment_header_extension_present = true;
        ctx.refs[0] = Some(HevcRefPic {
            pic_order_cnt: 8,
            flags: REF_ST_CURR_BEFORE,
        });
        ctx.refs[1] = Some(HevcRefPic {
            pic_order_cnt: 4,
            flags: REF_ST_CURR_BEFORE,
        });
        ctx.refs[2] = Some(HevcRefPic {
            pic_order_cnt: 16,
            flags: REF_ST_CURR_AFTER,
        });

        let mut w = BitWriter::with_capacity(128);
        w.write_u1(0); // first_slice = 0 -> slice_segment_address present
        w.write_ue(3); // slice_pic_parameter_set_id
        let addr_bits = ceil_log2(ctx.pic_size_in_ctbs_y);
        w.write_bits(17, addr_bits);
        for b in [1, 0, 1, 1, 0] {
            w.write_u1(b);
        }
        w.write_ue(0); // B slice
        w.write_u1(1); // pic_output_flag
        if separate_plane {
            w.write_bits(2, 2); // colour_plane_id
        }
        w.write_bits(12, 8); // poc_lsb
        w.write_u1(1); // st_rps_sps_flag
        w.write_bits(5, 3); // st_rps_idx
        w.write_u1(1); // slice_temporal_mvp_enabled_flag
        w.write_u1(1); // sao_luma
        if chroma_array_type != 0 {
            w.write_u1(0); // sao_chroma
        }
        w.write_u1(1); // num_ref_idx_active_override_flag
        w.write_ue(1); // num_l0_m1 = 1 (2 active refs)
        w.write_ue(0); // num_l1_m1 = 0 (1 active ref)
        // ref_pic_lists_modification (num_pic_total_curr = 3 -> ceil_log2 = 2 bits/entry)
        w.write_u1(1); // ref_pic_list_modification_flag_l0
        w.write_bits(2, 2);
        w.write_bits(0, 2);
        w.write_u1(1); // ref_pic_list_modification_flag_l1
        w.write_bits(1, 2);
        w.write_u1(1); // mvd_l1_zero_flag
        w.write_u1(1); // cabac_init_flag
        w.write_u1(1); // collocated_from_l0_flag = 1 (num_l0_m1 == 1 > 0)
        w.write_ue(1); // collocated_ref_idx
        // pred_weight_table (B slice, L0=2, L1=1)
        w.write_ue(3); // luma_log2_weight_denom
        if chroma_array_type != 0 {
            w.write_se(-1); // delta_chroma_log2_weight_denom
        }
        // L0 flags: luma=[1, 0], chroma=[0, 1]
        w.write_u1(1);
        w.write_u1(0);
        if chroma_array_type != 0 {
            w.write_u1(0);
            w.write_u1(1);
        }
        w.write_se(2); // L0[0] delta_luma_weight
        w.write_se(-4); // L0[0] luma_offset
        if chroma_array_type != 0 {
            w.write_se(1);
            w.write_se(-2);
            w.write_se(3);
            w.write_se(-1);
        }
        // L1 flags: luma=[1], chroma=[0]
        w.write_u1(1);
        if chroma_array_type != 0 {
            w.write_u1(0);
        }
        w.write_se(-3);
        w.write_se(5);
        w.write_ue(2); // five_minus_max_num_merge_cand
        w.write_se(-7); // slice_qp_delta
        w.write_se(2); // slice_cb_qp_offset
        w.write_se(-3); // slice_cr_qp_offset
        w.write_u1(u32::from(override_deblock));
        if override_deblock {
            w.write_u1(0); // slice_deblocking_filter_disabled_flag = 0
            w.write_se(-2); // slice_beta_offset_div2
            w.write_se(4); // slice_tc_offset_div2
        }
        w.write_u1(0); // slice_loop_filter_across_slices_enabled_flag (sao_luma == true)
        // entry_point_offsets: 3 offsets, 12 bits each
        w.write_ue(3);
        w.write_ue(11);
        w.write_bits(0x123, 12);
        w.write_bits(0x456, 12);
        w.write_bits(0x789, 12);
        // slice_segment_header_extension: 2 bytes
        w.write_ue(2);
        w.write_bits(0xaa, 8);
        w.write_bits(0x55, 8);
        let orig = finish_slice_nalu(1, 2, w, &cabac);

        let mut out = Vec::new();
        assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut out), Ok(true));
        let p = parse_rewritten_slice(&out, &ctx);
        assert!(!p.first_slice);
        assert_eq!(p.pps_id, 3);
        assert_eq!(p.slice_segment_address, 17);
        assert_eq!(p.extra_bits, vec![1, 0, 1, 1, 0]);
        assert_eq!(p.pic_output_flag, Some(true));
        assert_eq!(p.colour_plane_id, separate_plane.then_some(2));
        assert_eq!(p.list_mod_l0, vec![2, 0]);
        assert_eq!(p.list_mod_l1, vec![1]);
        assert_eq!(p.mvd_l1_zero, Some(true));
        assert_eq!(p.cabac_init, Some(true));
        assert_eq!(p.collocated_from_l0, Some(true));
        assert_eq!(p.collocated_ref_idx, Some(1));
        assert_eq!(p.five_minus_max_num_merge_cand, Some(2));
        assert_eq!(p.slice_qp_delta, -7);
        assert_eq!(p.slice_cb_qp_offset, Some(2));
        assert_eq!(p.slice_cr_qp_offset, Some(-3));
        assert_eq!(p.deblocking_override, Some(override_deblock));
        assert_eq!(p.deblocking_disabled, !override_deblock);
        assert_eq!(p.beta_offset_div2, override_deblock.then_some(-2));
        assert_eq!(p.tc_offset_div2, override_deblock.then_some(4));
        assert_eq!(p.loop_filter_across_slices, Some(false));
        assert_eq!(p.entry_point_offsets, vec![0x123, 0x456, 0x789]);
        assert_eq!(p.header_extension, vec![0xaa, 0x55]);
        assert_eq!(p.cabac_tail_ebsp, cabac);
    }
}

#[test]
fn passthrough_for_idr_dependent_non_vcl_fast_path_and_multi_slice_annexb() {
    let cabac = [0x99, 0x88, 0x77];
    let mut ctx = base_ctx(-2, 4); // negative POC (CRA leading RASL)
    ctx.dependent_slice_segments_enabled = true;
    ctx.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 0,
        flags: REF_ST_CURR_AFTER,
    });

    // IDR (NUT 19) -> untouched.
    let idr = emit_annexb_nalu(&[19 << 1, 1], &[0x80, 0x11, 0x22]);
    let mut out = Vec::new();
    assert_eq!(rewrite_slice_nalu(&idr, &ctx, None, &mut out), Ok(false));
    assert_eq!(out, idr);

    // Non-VCL PREFIX_SEI (NUT 39) -> untouched.
    let sei = emit_annexb_nalu(&[39 << 1, 1], &[0x05, 0x01, 0xaa, 0x80]);
    out.clear();
    assert_eq!(rewrite_slice_nalu(&sei, &ctx, None, &mut out), Ok(false));
    assert_eq!(out, sei);

    // Dependent slice segment -> untouched.
    let mut wd = BitWriter::with_capacity(16);
    wd.write_u1(0); // first_slice = 0
    wd.write_ue(0); // pps_id
    wd.write_u1(1); // dependent_slice_segment_flag = 1
    wd.write_bits(5, ceil_log2(ctx.pic_size_in_ctbs_y));
    let dep = finish_slice_nalu(8, 1, wd, &cabac);
    out.clear();
    assert_eq!(rewrite_slice_nalu(&dep, &ctx, None, &mut out), Ok(false));
    assert_eq!(out, dep);

    // Fast-path (`orig_num_st_rps == 0`) -> untouched.
    let fast_ctx = base_ctx(4, 0);
    assert!(!fast_ctx.needs_rps_rewrite());
    let raw = [1 << 1, 1, 0x80, 0x55];
    out.clear();
    assert_eq!(
        rewrite_slice_nalu(&raw, &fast_ctx, None, &mut out),
        Ok(false)
    );
    assert_eq!(&out[..4], &[0, 0, 0, 1]);
    assert_eq!(&out[4..], &raw);

    // Short Format multi-slice Annex-B buffer: RASL (NUT 9, negative POC -2) + dependent slice.
    let mut multi = write_simple_sps_rps_slice(&ctx, 9, 1, 1, 0, &cabac);
    multi.extend_from_slice(&dep);
    out.clear();
    assert_eq!(rewrite_annexb_slices(&multi, &ctx, &mut out), Ok(()));
    let dep_start = out.len() - dep.len();
    assert_eq!(&out[dep_start..], &dep);
    let parsed_indep = parse_rewritten_slice(&out[..dep_start], &ctx);
    assert_eq!(parsed_indep.nal_unit_type, 9);
    assert_eq!(parsed_indep.poc_st_curr_after, vec![0]);
    assert_eq!(parsed_indep.cabac_tail_ebsp, cabac);
}

#[test]
fn emulation_prevention_bytes_in_header_alignment_and_cabac_boundary() {
    let mut ctx = base_ctx(256, 4);
    ctx.num_extra_slice_header_bits = 7;
    ctx.slice_segment_header_extension_present = true;
    ctx.refs[0] = Some(HevcRefPic {
        pic_order_cnt: 255,
        flags: REF_ST_CURR_BEFORE,
    });
    // Valid EBSP CABAC tail with chained `00 00 03` emulation-prevention sequences.
    let cabac_ebsp = [0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x02, 0xaa];

    let mut w = BitWriter::with_capacity(64);
    w.write_u1(1); // first_slice
    w.write_ue(0); // pps_id
    w.write_bits(0, 7); // 7 extra zero bits
    w.write_ue(2); // I slice
    w.write_bits(0, 8); // poc_lsb = 0 (creates 00 00 run in prefix!)
    w.write_u1(1); // st_rps_sps_flag
    w.write_bits(0, 2); // st_rps_idx
    w.write_u1(0); // slice_temporal_mvp
    w.write_u1(0); // sao_luma
    w.write_u1(0); // sao_chroma
    w.write_se(0); // qp_delta
    w.write_u1(0); // loop_filter_across_slices
    // Extension bytes `[0x00, 0x00, 0x00, 0x01, 0x00, 0x00]` force `0x03` both mid-header AND
    // adjacent to `byte_alignment()`!
    w.write_ue(6);
    for b in [0x00u32, 0x00, 0x00, 0x01, 0x00, 0x00] {
        w.write_bits(b, 8);
    }
    let mut orig = Vec::new();
    emit_annexb_nalu_into(&mut orig, &[1 << 1, 1], &w.finish_rbsp());
    orig.extend_from_slice(&cabac_ebsp);
    assert!(
        orig[6..].windows(3).any(|win| win == [0x00, 0x00, 0x03]),
        "test input must contain emulation-prevention 0x03 bytes"
    );

    let mut out = Vec::new();
    assert_eq!(rewrite_slice_nalu(&orig, &ctx, None, &mut out), Ok(true));
    assert_valid_ebsp(&out[6..]);
    let parsed = parse_rewritten_slice(&out, &ctx);
    assert_eq!(parsed.poc_st_curr_before, vec![255]);
    assert_eq!(
        parsed.header_extension,
        vec![0x00, 0x00, 0x00, 0x01, 0x00, 0x00]
    );
    assert_eq!(parsed.cabac_tail_ebsp, cabac_ebsp);
}

#[test]
fn malformed_and_adversarial_inputs_return_errors_without_panicking() {
    let ctx = base_ctx(4, 4);
    let mut out = Vec::new();

    // Truncated / empty / short NALU.
    assert_eq!(
        rewrite_slice_nalu(&[], &ctx, None, &mut out),
        Err(SliceRewriteError::TruncatedHeader)
    );
    assert_eq!(
        rewrite_slice_nalu(&[0, 0, 0, 1, 2, 1], &ctx, None, &mut out),
        Err(SliceRewriteError::TruncatedHeader)
    );

    // Invalid slice_type == 3.
    let mut w = BitWriter::with_capacity(16);
    w.write_u1(1);
    w.write_ue(0);
    w.write_ue(3);
    let bad_st = emit_annexb_nalu(&[1 << 1, 1], &w.finish_rbsp());
    assert_eq!(
        rewrite_slice_nalu(&bad_st, &ctx, None, &mut out),
        Err(SliceRewriteError::InvalidSliceType)
    );

    // Invalid alignment (all-zero trailing byte -> alignment_bit_equal_to_one is 0).
    let mut wa = BitWriter::with_capacity(16);
    wa.write_u1(1); // first_slice
    wa.write_ue(0); // pps_id
    wa.write_ue(2); // I slice
    wa.write_bits(4, 8); // poc_lsb
    wa.write_u1(1); // st_rps_sps_flag
    wa.write_bits(0, 2);
    wa.write_u1(0); // temporal_mvp
    wa.write_u1(0); // sao_luma
    wa.write_u1(0); // sao_chroma
    wa.write_se(0); // qp_delta
    wa.write_u1(0); // loop_filter
    wa.write_bits(0, 16); // bogus alignment (zero bits where `1` expected)
    let bad_align = emit_annexb_nalu(&[1 << 1, 1], &wa.finish_rbsp());
    assert_eq!(
        rewrite_slice_nalu(&bad_align, &ctx, None, &mut out),
        Err(SliceRewriteError::InvalidAlignment)
    );

    // orig_num_st_rps > 64 rejected.
    let mut bad_ctx = base_ctx(4, 65);
    let valid_slice = write_simple_sps_rps_slice(&ctx, 1, 2, 0, 0, &[0xaa]);
    assert_eq!(
        rewrite_slice_nalu(&valid_slice, &bad_ctx, None, &mut out),
        Err(SliceRewriteError::InvalidRefPicSet)
    );

    // orig_num_st_rps == 0 && orig_num_lt_rps_sps > 0 with st_rps_sps_flag == 1 rejected.
    bad_ctx.orig_num_st_rps = 0;
    bad_ctx.long_term_ref_pics_present = true;
    bad_ctx.orig_num_lt_rps_sps = 2;
    assert_eq!(
        rewrite_slice_nalu(&valid_slice, &bad_ctx, None, &mut out),
        Err(SliceRewriteError::InvalidRefPicSet)
    );

    // All-zeros and all-0xFF adversarial buffers must never panic.
    let zeros = [0, 0, 0, 1, 1 << 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    assert!(rewrite_slice_nalu(&zeros, &ctx, None, &mut out).is_err());
    let ones = [0, 0, 0, 1, 1 << 1, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
    assert!(rewrite_slice_nalu(&ones, &ctx, None, &mut out).is_err());
}
