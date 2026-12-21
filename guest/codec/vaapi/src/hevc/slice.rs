//! H.265 §7.3.6.1 slice segment header parser/rewriter for VA-API HEVC decode.
//!
//! Copies the slice header prefix and full §7.3.6.1 suffix around the rewritten inline ST-RPS and
//! LT-RPS section, then appends the byte-aligned CABAC EBSP payload verbatim.

use super::rps::{HevcRefPic, MAX_HEVC_REFS, SliceHint, ceil_log2, rewrite_lt_rps, rewrite_st_rps};
use crate::bitstream::{
    BitReader, BitWriter, append_annexb_slice, emit_annexb_nalu_into, skip_start_code,
};

const SLICE_TYPE_B: u32 = 0;
const SLICE_TYPE_P: u32 = 1;
const SLICE_TYPE_I: u32 = 2;

const MAX_ENTRY_POINT_OFFSETS: u32 = 65_536;
const MAX_HEADER_EXT_BYTES: u32 = 1024;

#[derive(Clone, Debug)]
pub(crate) struct HevcSliceContext {
    pub curr_poc: i32,
    pub refs: [Option<HevcRefPic>; MAX_HEVC_REFS],
    pub pic_size_in_ctbs_y: u32,
    pub chroma_array_type: u8,
    pub poc_bits: u32,
    pub orig_num_st_rps: u8,
    pub orig_num_lt_rps_sps: u8,
    pub st_rps_bits: u32,
    pub num_extra_slice_header_bits: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub lists_modification_present: bool,
    pub long_term_ref_pics_present: bool,
    pub sps_temporal_mvp_enabled: bool,
    pub cabac_init_present: bool,
    pub output_flag_present: bool,
    pub dependent_slice_segments_enabled: bool,
    pub separate_colour_plane: bool,
    pub sample_adaptive_offset_enabled: bool,
    pub weighted_pred: bool,
    pub weighted_bipred: bool,
    pub pps_slice_chroma_qp_offsets_present: bool,
    pub deblocking_filter_override_enabled: bool,
    pub pps_disable_deblocking_filter: bool,
    pub pps_loop_filter_across_slices_enabled: bool,
    pub tiles_enabled: bool,
    pub entropy_coding_sync_enabled: bool,
    pub slice_segment_header_extension_present: bool,
}

impl HevcSliceContext {
    pub(crate) fn needs_rps_rewrite(&self) -> bool {
        self.orig_num_st_rps > 0
            || (self.long_term_ref_pics_present && self.orig_num_lt_rps_sps > 0)
    }

    pub(crate) fn pic_size_in_ctbs(
        pic_width_luma: u16,
        pic_height_luma: u16,
        log2_min_cb_minus3: u8,
        log2_diff_max_min_cb: u8,
    ) -> u32 {
        let ctb_log2 =
            (u32::from(log2_min_cb_minus3) + 3 + u32::from(log2_diff_max_min_cb)).clamp(3, 6);
        let ctb_size = 1u32 << ctb_log2;
        let w_ctbs = u32::from(pic_width_luma).div_ceil(ctb_size).max(1);
        let h_ctbs = u32::from(pic_height_luma).div_ceil(ctb_size).max(1);
        w_ctbs.saturating_mul(h_ctbs)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SliceRewriteError {
    TruncatedHeader,
    InvalidSliceType,
    InvalidAlignment,
    UnsupportedInterRpsPrediction,
    InvalidRefPicSet,
    InvalidRefCount,
    InvalidEntryPointOffsets,
    InvalidHeaderExtension,
}

struct BitCopier<'r, 'w, 'a> {
    r: &'r mut BitReader<'a>,
    w: &'w mut BitWriter,
}

impl<'r, 'w, 'a> BitCopier<'r, 'w, 'a> {
    fn copy_u1(&mut self) -> Result<u32, SliceRewriteError> {
        let bit = self
            .r
            .try_read_u1()
            .ok_or(SliceRewriteError::TruncatedHeader)?;
        self.w.write_u1(bit);
        Ok(bit)
    }

    fn copy_bits(&mut self, nbits: u32) -> Result<u32, SliceRewriteError> {
        let val = self
            .r
            .try_read_bits(nbits)
            .ok_or(SliceRewriteError::TruncatedHeader)?;
        self.w.write_bits(val, nbits);
        Ok(val)
    }

    fn copy_ue(&mut self) -> Result<u32, SliceRewriteError> {
        let val = self
            .r
            .try_read_ue()
            .ok_or(SliceRewriteError::TruncatedHeader)?;
        self.w.write_ue(val);
        Ok(val)
    }

    fn copy_se(&mut self) -> Result<i32, SliceRewriteError> {
        let val = self
            .r
            .try_read_se()
            .ok_or(SliceRewriteError::TruncatedHeader)?;
        self.w.write_se(val);
        Ok(val)
    }
}

fn copy_pred_weight_list(
    c: &mut BitCopier<'_, '_, '_>,
    chroma_array_type: u8,
    num_active: u32,
) -> Result<(), SliceRewriteError> {
    let mut luma_mask = 0u16;
    let mut chroma_mask = 0u16;
    for i in 0..num_active {
        if c.copy_u1()? != 0 {
            luma_mask |= 1u16 << i;
        }
    }
    if chroma_array_type != 0 {
        for i in 0..num_active {
            if c.copy_u1()? != 0 {
                chroma_mask |= 1u16 << i;
            }
        }
    }
    for i in 0..num_active {
        if (luma_mask & (1u16 << i)) != 0 {
            let _ = c.copy_se()?; // delta_luma_weight
            let _ = c.copy_se()?; // luma_offset
        }
        if (chroma_mask & (1u16 << i)) != 0 {
            for _ in 0..2 {
                let _ = c.copy_se()?; // delta_chroma_weight
                let _ = c.copy_se()?; // delta_chroma_offset
            }
        }
    }
    Ok(())
}

fn copy_pred_weight_table(
    c: &mut BitCopier<'_, '_, '_>,
    chroma_array_type: u8,
    slice_type: u32,
    num_l0: u32,
    num_l1: u32,
) -> Result<(), SliceRewriteError> {
    let _ = c.copy_ue()?; // luma_log2_weight_denom
    if chroma_array_type != 0 {
        let _ = c.copy_se()?; // delta_chroma_log2_weight_denom
    }
    copy_pred_weight_list(c, chroma_array_type, num_l0)?;
    if slice_type == SLICE_TYPE_B {
        copy_pred_weight_list(c, chroma_array_type, num_l1)?;
    }
    Ok(())
}

fn copy_inter_slice_suffix(
    c: &mut BitCopier<'_, '_, '_>,
    ctx: &HevcSliceContext,
    slice_type: u32,
    num_pic_total_curr: u32,
    slice_temporal_mvp: bool,
) -> Result<(), SliceRewriteError> {
    let mut num_l0_m1 = u32::from(ctx.num_ref_idx_l0_default_active_minus1);
    let mut num_l1_m1 = u32::from(ctx.num_ref_idx_l1_default_active_minus1);
    if c.copy_u1()? != 0 {
        num_l0_m1 = c.copy_ue()?;
        if slice_type == SLICE_TYPE_B {
            num_l1_m1 = c.copy_ue()?;
        }
    }
    if num_l0_m1 >= MAX_HEVC_REFS as u32
        || (slice_type == SLICE_TYPE_B && num_l1_m1 >= MAX_HEVC_REFS as u32)
    {
        return Err(SliceRewriteError::InvalidRefCount);
    }

    if ctx.lists_modification_present && num_pic_total_curr > 1 {
        let entry_bits = ceil_log2(num_pic_total_curr);
        if c.copy_u1()? != 0 {
            for _ in 0..=num_l0_m1 {
                let _ = c.copy_bits(entry_bits)?;
            }
        }
        if slice_type == SLICE_TYPE_B && c.copy_u1()? != 0 {
            for _ in 0..=num_l1_m1 {
                let _ = c.copy_bits(entry_bits)?;
            }
        }
    }

    if slice_type == SLICE_TYPE_B {
        let _ = c.copy_u1()?; // mvd_l1_zero_flag
    }
    if ctx.cabac_init_present {
        let _ = c.copy_u1()?; // cabac_init_flag
    }
    if slice_temporal_mvp {
        let collocated_from_l0 = if slice_type == SLICE_TYPE_B {
            c.copy_u1()? != 0
        } else {
            true
        };
        if (collocated_from_l0 && num_l0_m1 > 0) || (!collocated_from_l0 && num_l1_m1 > 0) {
            let _ = c.copy_ue()?; // collocated_ref_idx
        }
    }
    if (ctx.weighted_pred && slice_type == SLICE_TYPE_P)
        || (ctx.weighted_bipred && slice_type == SLICE_TYPE_B)
    {
        copy_pred_weight_table(
            c,
            ctx.chroma_array_type,
            slice_type,
            num_l0_m1 + 1,
            num_l1_m1 + 1,
        )?;
    }
    let _ = c.copy_ue()?; // five_minus_max_num_merge_cand
    Ok(())
}

fn copy_slice_header_suffix(
    c: &mut BitCopier<'_, '_, '_>,
    ctx: &HevcSliceContext,
    slice_type: u32,
    num_pic_total_curr: u32,
) -> Result<(), SliceRewriteError> {
    let slice_temporal_mvp = if ctx.sps_temporal_mvp_enabled {
        c.copy_u1()? != 0
    } else {
        false
    };

    let (sao_luma, sao_chroma) = if ctx.sample_adaptive_offset_enabled {
        let luma = c.copy_u1()? != 0;
        let chroma = if ctx.chroma_array_type != 0 {
            c.copy_u1()? != 0
        } else {
            false
        };
        (luma, chroma)
    } else {
        (false, false)
    };

    if slice_type == SLICE_TYPE_P || slice_type == SLICE_TYPE_B {
        copy_inter_slice_suffix(c, ctx, slice_type, num_pic_total_curr, slice_temporal_mvp)?;
    }

    let _ = c.copy_se()?; // slice_qp_delta
    if ctx.pps_slice_chroma_qp_offsets_present {
        let _ = c.copy_se()?; // slice_cb_qp_offset
        let _ = c.copy_se()?; // slice_cr_qp_offset
    }

    let mut deblocking_disabled = ctx.pps_disable_deblocking_filter;
    if ctx.deblocking_filter_override_enabled && c.copy_u1()? != 0 {
        deblocking_disabled = c.copy_u1()? != 0;
        if !deblocking_disabled {
            let _ = c.copy_se()?; // slice_beta_offset_div2
            let _ = c.copy_se()?; // slice_tc_offset_div2
        }
    }
    if ctx.pps_loop_filter_across_slices_enabled && (sao_luma || sao_chroma || !deblocking_disabled)
    {
        let _ = c.copy_u1()?; // slice_loop_filter_across_slices_enabled_flag
    }

    if ctx.tiles_enabled || ctx.entropy_coding_sync_enabled {
        let num_offsets = c.copy_ue()?;
        if num_offsets > MAX_ENTRY_POINT_OFFSETS {
            return Err(SliceRewriteError::InvalidEntryPointOffsets);
        }
        if num_offsets > 0 {
            let offset_len_minus1 = c.copy_ue()?;
            if offset_len_minus1 > 31 {
                return Err(SliceRewriteError::InvalidEntryPointOffsets);
            }
            for _ in 0..num_offsets {
                let _ = c.copy_bits(offset_len_minus1 + 1)?;
            }
        }
    }

    if ctx.slice_segment_header_extension_present {
        let ext_len = c.copy_ue()?;
        if ext_len > MAX_HEADER_EXT_BYTES {
            return Err(SliceRewriteError::InvalidHeaderExtension);
        }
        for _ in 0..ext_len {
            let _ = c.copy_bits(8)?;
        }
    }
    Ok(())
}

/// Parses and copies the slice header prefix up to `slice_pic_order_cnt_lsb`.
/// Returns `Ok(None)` when `dependent_slice_segment_flag == 1`, or `Ok(Some(slice_type))`.
fn copy_slice_header_prefix(
    c: &mut BitCopier<'_, '_, '_>,
    ctx: &HevcSliceContext,
    nut: u8,
) -> Result<Option<u32>, SliceRewriteError> {
    let first_slice = c.copy_u1()? != 0;
    if (16..=23).contains(&nut) {
        let _ = c.copy_u1()?; // no_output_of_prior_pics_flag
    }
    let _ = c.copy_ue()?; // slice_pic_parameter_set_id
    if !first_slice {
        if ctx.dependent_slice_segments_enabled && c.copy_u1()? != 0 {
            return Ok(None);
        }
        let addr_bits = ceil_log2(ctx.pic_size_in_ctbs_y);
        if addr_bits > 0 {
            let _ = c.copy_bits(addr_bits)?; // slice_segment_address
        }
    }
    for _ in 0..ctx.num_extra_slice_header_bits {
        let _ = c.copy_u1()?;
    }
    let st = c.copy_ue()?;
    if st > SLICE_TYPE_I {
        return Err(SliceRewriteError::InvalidSliceType);
    }
    if ctx.output_flag_present {
        let _ = c.copy_u1()?; // pic_output_flag
    }
    if ctx.separate_colour_plane {
        let _ = c.copy_bits(2)?; // colour_plane_id
    }
    let _ = c.copy_bits(ctx.poc_bits)?; // slice_pic_order_cnt_lsb
    Ok(Some(st))
}

/// Appends `nalu` (with Annex-B start code) into `out`, rewriting the RPS section of non-IDR
/// independent slice headers into inline RPS when `ctx.needs_rps_rewrite()` is true.
///
/// Returns `Ok(true)` if the slice header was rewritten, or `Ok(false)` if appended verbatim
/// (IDR, non-VCL NALU, dependent slice segment, or stream with no SPS RPS tables).
pub(crate) fn rewrite_slice_nalu(
    nalu: &[u8],
    ctx: &HevcSliceContext,
    hint: Option<&SliceHint>,
    out: &mut Vec<u8>,
) -> Result<bool, SliceRewriteError> {
    if !ctx.needs_rps_rewrite() {
        append_annexb_slice(out, nalu);
        return Ok(false);
    }

    let skip = skip_start_code(nalu);
    let raw = nalu
        .get(skip..)
        .filter(|s| s.len() >= 3)
        .ok_or(SliceRewriteError::TruncatedHeader)?;
    let nal_hdr = &raw[..2];
    let nut = (nal_hdr[0] >> 1) & 0x3f;
    // Non-VCL NALUs (>= 32) and IDR_W_RADL (19) / IDR_N_LP (20) carry no RPS section.
    if nut >= 32 || nut == 19 || nut == 20 {
        append_annexb_slice(out, nalu);
        return Ok(false);
    }

    let mut r = BitReader::new(&raw[2..]);
    let mut w = BitWriter::with_capacity(64);
    let Some(slice_type) = copy_slice_header_prefix(
        &mut BitCopier {
            r: &mut r,
            w: &mut w,
        },
        ctx,
        nut,
    )?
    else {
        append_annexb_slice(out, nalu);
        return Ok(false);
    };

    let st_curr = rewrite_st_rps(&mut r, &mut w, ctx)?;
    let lt_curr = rewrite_lt_rps(&mut r, &mut w, ctx, hint)?;
    let num_pic_total_curr = st_curr.saturating_add(lt_curr);

    copy_slice_header_suffix(
        &mut BitCopier {
            r: &mut r,
            w: &mut w,
        },
        ctx,
        slice_type,
        num_pic_total_curr,
    )?;
    if !r.try_read_byte_alignment() {
        return Err(SliceRewriteError::InvalidAlignment);
    }

    let payload_offset = 2 + r.byte_pos();
    let new_header_rbsp = w.finish_rbsp();
    emit_annexb_nalu_into(out, nal_hdr, &new_header_rbsp);
    // `new_header_rbsp` ends with `byte_alignment()` (guaranteed non-zero final byte), so
    // appending the byte-aligned CABAC EBSP tail directly preserves all `0x03` framing.
    out.extend_from_slice(&raw[payload_offset..]);
    Ok(true)
}

fn find_next_start_code(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some(i);
            }
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Rewrites one or more NALUs inside a Short Format `VASliceDataBufferType` (raw single NALU or
/// Annex-B start-code-delimited sequence of slices).
pub(crate) fn rewrite_annexb_slices(
    data: &[u8],
    ctx: &HevcSliceContext,
    out: &mut Vec<u8>,
) -> Result<(), SliceRewriteError> {
    if !ctx.needs_rps_rewrite() {
        append_annexb_slice(out, data);
        return Ok(());
    }
    let first_sc = skip_start_code(data);
    if first_sc == 0 {
        rewrite_slice_nalu(data, ctx, None, out)?;
        return Ok(());
    }
    let mut start = 0usize;
    while start < data.len() {
        let sc_len = skip_start_code(&data[start..]);
        let search_from = start + sc_len;
        let end = find_next_start_code(data, search_from).unwrap_or(data.len());
        rewrite_slice_nalu(&data[start..end], ctx, None, out)?;
        start = end;
    }
    Ok(())
}
