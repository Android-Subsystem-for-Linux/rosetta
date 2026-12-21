//! Clean-room H.265 §7.3.6.1 / §8.3.2 Annex-B parser used exclusively to verify rewritten slices
//! independently of `crate::bitstream::BitReader` and `hevc::slice`.

use super::{rps::ceil_log2, slice::HevcSliceContext};

/// Asserts that `ebsp` (after start code and 2-byte NAL header) contains no unescaped start-code
/// emulation patterns (`00 00 00..02`) and no invalid `00 00 03 xx` (with `xx >= 0x04`).
pub(super) fn assert_valid_ebsp(ebsp: &[u8]) {
    let mut zeros = 0u32;
    for (i, &b) in ebsp.iter().enumerate() {
        if zeros >= 2 {
            assert!(
                b >= 0x03,
                "unescaped start-code pattern 00 00 {b:#04x} at EBSP offset {i}"
            );
            if b == 0x03 {
                if let Some(&next) = ebsp.get(i + 1) {
                    assert!(
                        next <= 0x03,
                        "invalid emulation-prevention byte 00 00 03 {next:#04x} at EBSP offset {i}"
                    );
                }
                zeros = 0;
                continue;
            }
        }
        zeros = if b == 0x00 { zeros + 1 } else { 0 };
    }
}

struct CleanBitReader {
    rbsp: Vec<u8>,
    /// Maps each RBSP byte index to its starting EBSP byte offset.
    rbsp_to_ebsp_end: Vec<usize>,
    bit_pos: usize,
}

impl CleanBitReader {
    fn from_ebsp(ebsp: &[u8]) -> Self {
        assert_valid_ebsp(ebsp);
        let mut rbsp = Vec::with_capacity(ebsp.len());
        let mut rbsp_to_ebsp_end = Vec::with_capacity(ebsp.len());
        let mut zeros = 0u32;
        for (i, &b) in ebsp.iter().enumerate() {
            if zeros >= 2 && b == 0x03 {
                zeros = 0;
                continue;
            }
            rbsp.push(b);
            rbsp_to_ebsp_end.push(i + 1);
            zeros = if b == 0x00 { zeros + 1 } else { 0 };
        }
        Self {
            rbsp,
            rbsp_to_ebsp_end,
            bit_pos: 0,
        }
    }

    fn read_u1(&mut self) -> u32 {
        let byte_idx = self.bit_pos / 8;
        let bit_in_byte = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        u32::from((self.rbsp[byte_idx] >> bit_in_byte) & 1)
    }

    fn read_bits(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.read_u1();
        }
        v
    }

    fn read_ue(&mut self) -> u32 {
        let mut zeros = 0u32;
        while self.read_u1() == 0 {
            zeros += 1;
        }
        if zeros == 0 {
            0
        } else {
            ((1u32 << zeros) - 1) + self.read_bits(zeros)
        }
    }

    fn read_se(&mut self) -> i32 {
        let code = u64::from(self.read_ue());
        if (code & 1) != 0 {
            ((code + 1) >> 1) as i32
        } else {
            -((code >> 1) as i64) as i32
        }
    }

    fn read_byte_alignment(&mut self) -> usize {
        assert_eq!(self.read_u1(), 1, "alignment_bit_equal_to_one must be 1");
        while !self.bit_pos.is_multiple_of(8) {
            assert_eq!(self.read_u1(), 0, "alignment_bit_equal_to_zero must be 0");
        }
        let rbsp_bytes = self.bit_pos / 8;
        self.rbsp_to_ebsp_end[rbsp_bytes - 1]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParsedSlice {
    pub nal_unit_type: u8,
    pub first_slice: bool,
    pub no_output_of_prior_pics: Option<bool>,
    pub pps_id: u32,
    pub dependent: bool,
    pub slice_segment_address: u32,
    pub extra_bits: Vec<u32>,
    pub slice_type: u32,
    pub pic_output_flag: Option<bool>,
    pub colour_plane_id: Option<u32>,
    pub poc_lsb: u32,
    pub poc_st_curr_before: Vec<i32>,
    pub poc_st_curr_after: Vec<i32>,
    pub poc_st_foll: Vec<i32>,
    /// `(poc_lsb, Option<full_poc>)` for LT refs used by current pic.
    pub poc_lt_curr: Vec<(u32, Option<i32>)>,
    /// `(poc_lsb, Option<full_poc>)` for LT refs not used by current pic.
    pub poc_lt_foll: Vec<(u32, Option<i32>)>,
    pub num_pic_total_curr: u32,
    pub slice_temporal_mvp: bool,
    pub sao_luma: bool,
    pub sao_chroma: bool,
    pub num_l0_m1: u32,
    pub num_l1_m1: u32,
    pub list_mod_l0: Vec<u32>,
    pub list_mod_l1: Vec<u32>,
    pub mvd_l1_zero: Option<bool>,
    pub cabac_init: Option<bool>,
    pub collocated_from_l0: Option<bool>,
    pub collocated_ref_idx: Option<u32>,
    pub pred_weights: Vec<i32>,
    pub five_minus_max_num_merge_cand: Option<u32>,
    pub slice_qp_delta: i32,
    pub slice_cb_qp_offset: Option<i32>,
    pub slice_cr_qp_offset: Option<i32>,
    pub deblocking_override: Option<bool>,
    pub deblocking_disabled: bool,
    pub beta_offset_div2: Option<i32>,
    pub tc_offset_div2: Option<i32>,
    pub loop_filter_across_slices: Option<bool>,
    pub entry_point_offsets: Vec<u32>,
    pub header_extension: Vec<u8>,
    pub cabac_tail_ebsp: Vec<u8>,
}

fn parse_pred_weight_list(
    r: &mut CleanBitReader,
    chroma_array_type: u8,
    num_active: u32,
    out: &mut Vec<i32>,
) {
    let luma: Vec<bool> = (0..num_active).map(|_| r.read_u1() != 0).collect();
    let chroma: Vec<bool> = if chroma_array_type != 0 {
        (0..num_active).map(|_| r.read_u1() != 0).collect()
    } else {
        vec![false; num_active as usize]
    };
    for i in 0..(num_active as usize) {
        if luma[i] {
            out.push(r.read_se());
            out.push(r.read_se());
        }
        if chroma[i] {
            for _ in 0..4 {
                out.push(r.read_se());
            }
        }
    }
}

/// Parses a rewritten Annex-B slice NALU assuming the synthesized SPS (`num_st = 0`, `num_lt_sps = 0`)
/// and evaluates H.265 §8.3.2 reference picture sets against `ctx.curr_poc`.
pub(super) fn parse_rewritten_slice(annexb: &[u8], ctx: &HevcSliceContext) -> ParsedSlice {
    assert_eq!(
        &annexb[..4],
        &[0, 0, 0, 1],
        "must start with 4-byte start code"
    );
    let nal_unit_type = (annexb[4] >> 1) & 0x3f;
    let ebsp = &annexb[6..];
    let mut r = CleanBitReader::from_ebsp(ebsp);

    let first_slice = r.read_u1() != 0;
    let no_output_of_prior_pics = (16..=23).contains(&nal_unit_type).then(|| r.read_u1() != 0);
    let pps_id = r.read_ue();
    let mut dependent = false;
    let mut slice_segment_address = 0u32;
    if !first_slice {
        if ctx.dependent_slice_segments_enabled {
            dependent = r.read_u1() != 0;
        }
        let addr_bits = ceil_log2(ctx.pic_size_in_ctbs_y);
        if addr_bits > 0 {
            slice_segment_address = r.read_bits(addr_bits);
        }
    }
    assert!(
        !dependent,
        "parse_rewritten_slice expects an independent slice"
    );

    let extra_bits: Vec<u32> = (0..ctx.num_extra_slice_header_bits)
        .map(|_| r.read_u1())
        .collect();
    let slice_type = r.read_ue();
    let pic_output_flag = ctx.output_flag_present.then(|| r.read_u1() != 0);
    let colour_plane_id = ctx.separate_colour_plane.then(|| r.read_bits(2));
    let poc_lsb = r.read_bits(ctx.poc_bits);

    // Target SPS has `num_short_term_ref_pic_sets = 0`, so `st_rps_sps_flag` MUST be 0 and
    // `inter_ref_pic_set_prediction_flag` is omitted.
    assert_eq!(
        r.read_u1(),
        0,
        "rewritten slice must have st_rps_sps_flag == 0"
    );
    let num_neg = r.read_ue();
    let num_pos = r.read_ue();

    let mut poc_st_curr_before = Vec::new();
    let mut poc_st_curr_after = Vec::new();
    let mut poc_st_foll = Vec::new();

    let mut prev_delta = 0i32;
    for _ in 0..num_neg {
        let delta = prev_delta - (r.read_ue() as i32 + 1);
        let used = r.read_u1() != 0;
        prev_delta = delta;
        let poc = ctx.curr_poc + delta;
        if used {
            poc_st_curr_before.push(poc);
        } else {
            poc_st_foll.push(poc);
        }
    }
    prev_delta = 0;
    for _ in 0..num_pos {
        let delta = prev_delta + (r.read_ue() as i32 + 1);
        let used = r.read_u1() != 0;
        prev_delta = delta;
        let poc = ctx.curr_poc + delta;
        if used {
            poc_st_curr_after.push(poc);
        } else {
            poc_st_foll.push(poc);
        }
    }

    // Target SPS has `num_long_term_ref_pics_sps = 0`, so `num_long_term_sps` is omitted.
    let mut poc_lt_curr = Vec::new();
    let mut poc_lt_foll = Vec::new();
    if ctx.long_term_ref_pics_present {
        let max_poc_lsb = 1i64 << ctx.poc_bits;
        let curr_msb = i64::from(ctx.curr_poc).div_euclid(max_poc_lsb) * max_poc_lsb;
        let num_lt = r.read_ue();
        let mut prev_cycle = 0i64;
        for _ in 0..num_lt {
            let lsb = r.read_bits(ctx.poc_bits);
            let used = r.read_u1() != 0;
            let msb_present = r.read_u1() != 0;
            let full_poc = if msb_present {
                let cycle = prev_cycle + i64::from(r.read_ue());
                prev_cycle = cycle;
                Some((curr_msb - cycle * max_poc_lsb + i64::from(lsb)) as i32)
            } else {
                None
            };
            if used {
                poc_lt_curr.push((lsb, full_poc));
            } else {
                poc_lt_foll.push((lsb, full_poc));
            }
        }
    }

    let num_pic_total_curr =
        (poc_st_curr_before.len() + poc_st_curr_after.len() + poc_lt_curr.len()) as u32;
    let slice_temporal_mvp = if ctx.sps_temporal_mvp_enabled {
        r.read_u1() != 0
    } else {
        false
    };
    let (sao_luma, sao_chroma) = if ctx.sample_adaptive_offset_enabled {
        let l = r.read_u1() != 0;
        let c = if ctx.chroma_array_type != 0 {
            r.read_u1() != 0
        } else {
            false
        };
        (l, c)
    } else {
        (false, false)
    };

    let mut num_l0_m1 = u32::from(ctx.num_ref_idx_l0_default_active_minus1);
    let mut num_l1_m1 = u32::from(ctx.num_ref_idx_l1_default_active_minus1);
    let mut list_mod_l0 = Vec::new();
    let mut list_mod_l1 = Vec::new();
    let mut mvd_l1_zero = None;
    let mut cabac_init = None;
    let mut collocated_from_l0 = None;
    let mut collocated_ref_idx = None;
    let mut pred_weights = Vec::new();
    let five_minus_max_num_merge_cand = if slice_type == 0 || slice_type == 1 {
        if r.read_u1() != 0 {
            num_l0_m1 = r.read_ue();
            if slice_type == 0 {
                num_l1_m1 = r.read_ue();
            }
        }
        if ctx.lists_modification_present && num_pic_total_curr > 1 {
            let bits = ceil_log2(num_pic_total_curr);
            if r.read_u1() != 0 {
                for _ in 0..=num_l0_m1 {
                    list_mod_l0.push(r.read_bits(bits));
                }
            }
            if slice_type == 0 && r.read_u1() != 0 {
                for _ in 0..=num_l1_m1 {
                    list_mod_l1.push(r.read_bits(bits));
                }
            }
        }
        if slice_type == 0 {
            mvd_l1_zero = Some(r.read_u1() != 0);
        }
        if ctx.cabac_init_present {
            cabac_init = Some(r.read_u1() != 0);
        }
        if slice_temporal_mvp {
            let from_l0 = if slice_type == 0 {
                r.read_u1() != 0
            } else {
                true
            };
            collocated_from_l0 = Some(from_l0);
            if (from_l0 && num_l0_m1 > 0) || (!from_l0 && num_l1_m1 > 0) {
                collocated_ref_idx = Some(r.read_ue());
            }
        }
        if (ctx.weighted_pred && slice_type == 1) || (ctx.weighted_bipred && slice_type == 0) {
            pred_weights.push(r.read_ue() as i32);
            if ctx.chroma_array_type != 0 {
                pred_weights.push(r.read_se());
            }
            parse_pred_weight_list(
                &mut r,
                ctx.chroma_array_type,
                num_l0_m1 + 1,
                &mut pred_weights,
            );
            if slice_type == 0 {
                parse_pred_weight_list(
                    &mut r,
                    ctx.chroma_array_type,
                    num_l1_m1 + 1,
                    &mut pred_weights,
                );
            }
        }
        Some(r.read_ue())
    } else {
        None
    };

    let slice_qp_delta = r.read_se();
    let (slice_cb_qp_offset, slice_cr_qp_offset) = if ctx.pps_slice_chroma_qp_offsets_present {
        (Some(r.read_se()), Some(r.read_se()))
    } else {
        (None, None)
    };
    let mut deblocking_disabled = ctx.pps_disable_deblocking_filter;
    let mut deblocking_override = None;
    let mut beta_offset_div2 = None;
    let mut tc_offset_div2 = None;
    if ctx.deblocking_filter_override_enabled {
        let ov = r.read_u1() != 0;
        deblocking_override = Some(ov);
        if ov {
            deblocking_disabled = r.read_u1() != 0;
            if !deblocking_disabled {
                beta_offset_div2 = Some(r.read_se());
                tc_offset_div2 = Some(r.read_se());
            }
        }
    }
    let loop_filter_across_slices = if ctx.pps_loop_filter_across_slices_enabled
        && (sao_luma || sao_chroma || !deblocking_disabled)
    {
        Some(r.read_u1() != 0)
    } else {
        None
    };

    let mut entry_point_offsets = Vec::new();
    if ctx.tiles_enabled || ctx.entropy_coding_sync_enabled {
        let n = r.read_ue();
        if n > 0 {
            let len_m1 = r.read_ue();
            for _ in 0..n {
                entry_point_offsets.push(r.read_bits(len_m1 + 1));
            }
        }
    }
    let mut header_extension = Vec::new();
    if ctx.slice_segment_header_extension_present {
        let ext_len = r.read_ue();
        for _ in 0..ext_len {
            header_extension.push(r.read_bits(8) as u8);
        }
    }

    let payload_ebsp_offset = r.read_byte_alignment();
    let cabac_tail_ebsp = ebsp[payload_ebsp_offset..].to_vec();

    ParsedSlice {
        nal_unit_type,
        first_slice,
        no_output_of_prior_pics,
        pps_id,
        dependent,
        slice_segment_address,
        extra_bits,
        slice_type,
        pic_output_flag,
        colour_plane_id,
        poc_lsb,
        poc_st_curr_before,
        poc_st_curr_after,
        poc_st_foll,
        poc_lt_curr,
        poc_lt_foll,
        num_pic_total_curr,
        slice_temporal_mvp,
        sao_luma,
        sao_chroma,
        num_l0_m1,
        num_l1_m1,
        list_mod_l0,
        list_mod_l1,
        mvd_l1_zero,
        cabac_init,
        collocated_from_l0,
        collocated_ref_idx,
        pred_weights,
        five_minus_max_num_merge_cand,
        slice_qp_delta,
        slice_cb_qp_offset,
        slice_cr_qp_offset,
        deblocking_override,
        deblocking_disabled,
        beta_offset_div2,
        tc_offset_div2,
        loop_filter_across_slices,
        entry_point_offsets,
        header_extension,
        cabac_tail_ebsp,
    }
}
