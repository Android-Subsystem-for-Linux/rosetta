//! H.265 §7.3.6.1 / §7.3.7 short-term and long-term RPS rewriting for VA-API HEVC slices.
//!
//! VA-API omits original SPS ST-RPS/LT-RPS table definitions while supplying the resolved DPB
//! reference picture set (`CurrPic` + `ReferenceFrames[15]`). Rewriting the slice header's RPS
//! section into inline form matching synthesized SPS (`num_short_term_ref_pic_sets = 0`,
//! `num_long_term_ref_pics_sps = 0`) preserves exact DPB state and reference picture lists.

use super::slice::{HevcSliceContext, SliceRewriteError};
use crate::bitstream::{BitReader, BitWriter};

pub(crate) const REF_INVALID: u32 = 0x0000_0001;
pub(crate) const REF_LONG_TERM: u32 = 0x0000_0008;
pub(crate) const REF_ST_CURR_BEFORE: u32 = 0x0000_0010;
pub(crate) const REF_ST_CURR_AFTER: u32 = 0x0000_0020;
pub(crate) const REF_LT_CURR: u32 = 0x0000_0040;

pub(crate) const MAX_HEVC_REFS: usize = 15;
const MAX_SPS_ST_RPS: u8 = 64;
const MAX_SPS_LT_REFS: u32 = 32;
const MAX_ST_DELTA_POC: u32 = 32_768;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HevcRefPic {
    pub pic_order_cnt: i32,
    pub flags: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SliceHint {
    pub ref_pic_list: [[u8; MAX_HEVC_REFS]; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StRefEntry {
    abs_delta: u32,
    used: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InlineLtEntry {
    poc_lsb: u32,
    used: bool,
    msb_present: bool,
    msb_cycle_delta: u32,
    msb_cycle: Option<u32>,
}

pub(crate) fn ceil_log2(n: u32) -> u32 {
    if n <= 1 { 0 } else { (n - 1).ilog2() + 1 }
}

fn insert_sorted_st(
    list: &mut [StRefEntry; MAX_HEVC_REFS],
    len: &mut usize,
    abs_delta: u32,
    used: bool,
) {
    for entry in &mut list[..*len] {
        if entry.abs_delta == abs_delta {
            entry.used |= used;
            return;
        }
    }
    let mut idx = *len;
    while idx > 0 && list[idx - 1].abs_delta > abs_delta {
        list[idx] = list[idx - 1];
        idx -= 1;
    }
    list[idx] = StRefEntry { abs_delta, used };
    *len += 1;
}

fn write_st_deltas(w: &mut BitWriter, entries: &[StRefEntry]) -> Result<(), SliceRewriteError> {
    let mut prev = 0u32;
    for entry in entries {
        let diff = entry
            .abs_delta
            .checked_sub(prev)
            .filter(|&d| (1..=MAX_ST_DELTA_POC).contains(&d))
            .ok_or(SliceRewriteError::InvalidRefPicSet)?;
        w.write_ue(diff - 1);
        w.write_u1(u32::from(entry.used));
        prev = entry.abs_delta;
    }
    Ok(())
}

/// Skips the original ST-RPS syntax in `r` and emits an equivalent inline ST-RPS in `w` for a
/// target SPS with `num_short_term_ref_pic_sets = 0`. Returns `NumStCurr`.
pub(crate) fn rewrite_st_rps(
    r: &mut BitReader<'_>,
    w: &mut BitWriter,
    ctx: &HevcSliceContext,
) -> Result<u32, SliceRewriteError> {
    skip_orig_st_rps(r, ctx)?;

    let mut neg = [StRefEntry {
        abs_delta: 0,
        used: false,
    }; MAX_HEVC_REFS];
    let mut pos = [StRefEntry {
        abs_delta: 0,
        used: false,
    }; MAX_HEVC_REFS];
    let (mut neg_len, mut pos_len) = (0usize, 0usize);

    for rf in ctx.refs.into_iter().flatten() {
        if (rf.flags & (REF_INVALID | REF_LONG_TERM)) != 0 {
            continue;
        }
        let delta = i64::from(rf.pic_order_cnt) - i64::from(ctx.curr_poc);
        if delta < 0 {
            let abs_delta =
                u32::try_from(-delta).map_err(|_| SliceRewriteError::InvalidRefPicSet)?;
            insert_sorted_st(
                &mut neg,
                &mut neg_len,
                abs_delta,
                (rf.flags & REF_ST_CURR_BEFORE) != 0,
            );
        } else if delta > 0 {
            let abs_delta =
                u32::try_from(delta).map_err(|_| SliceRewriteError::InvalidRefPicSet)?;
            insert_sorted_st(
                &mut pos,
                &mut pos_len,
                abs_delta,
                (rf.flags & REF_ST_CURR_AFTER) != 0,
            );
        }
    }

    // Target SPS has `num_short_term_ref_pic_sets = 0`, so `st_ref_pic_set(0)` omits
    // `inter_ref_pic_set_prediction_flag`.
    w.write_u1(0); // short_term_ref_pic_set_sps_flag = 0
    w.write_ue(neg_len as u32);
    w.write_ue(pos_len as u32);
    write_st_deltas(w, &neg[..neg_len])?;
    write_st_deltas(w, &pos[..pos_len])?;

    let st_curr = neg[..neg_len].iter().filter(|e| e.used).count()
        + pos[..pos_len].iter().filter(|e| e.used).count();
    Ok(st_curr as u32)
}

fn skip_orig_st_rps(
    r: &mut BitReader<'_>,
    ctx: &HevcSliceContext,
) -> Result<(), SliceRewriteError> {
    if ctx.orig_num_st_rps > MAX_SPS_ST_RPS {
        return Err(SliceRewriteError::InvalidRefPicSet);
    }
    let orig_sps_flag = r.try_read_u1().ok_or(SliceRewriteError::TruncatedHeader)?;
    if orig_sps_flag != 0 {
        if ctx.orig_num_st_rps == 0 {
            return Err(SliceRewriteError::InvalidRefPicSet);
        }
        let idx_bits = ceil_log2(u32::from(ctx.orig_num_st_rps));
        if idx_bits > 0 && !r.try_skip_bits(idx_bits) {
            return Err(SliceRewriteError::TruncatedHeader);
        }
        return Ok(());
    }
    if ctx.st_rps_bits > 0 {
        if !r.try_skip_bits(ctx.st_rps_bits) {
            return Err(SliceRewriteError::TruncatedHeader);
        }
        return Ok(());
    }
    if ctx.orig_num_st_rps > 0 {
        let inter_pred = r.try_read_u1().ok_or(SliceRewriteError::TruncatedHeader)?;
        if inter_pred != 0 {
            return Err(SliceRewriteError::UnsupportedInterRpsPrediction);
        }
    }
    let num_neg = r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?;
    let num_pos = r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?;
    if num_neg.saturating_add(num_pos) > MAX_HEVC_REFS as u32 {
        return Err(SliceRewriteError::InvalidRefPicSet);
    }
    for _ in 0..(num_neg + num_pos) {
        let _ = r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?;
        let _ = r.try_read_u1().ok_or(SliceRewriteError::TruncatedHeader)?;
    }
    Ok(())
}

/// Rewrites the LT-RPS section in `r` into inline LT-RPS in `w` matching synthesized SPS
/// (`num_long_term_ref_pics_sps = 0`). Returns `NumLtCurr`.
pub(crate) fn rewrite_lt_rps(
    r: &mut BitReader<'_>,
    w: &mut BitWriter,
    ctx: &HevcSliceContext,
    hint: Option<&SliceHint>,
) -> Result<u32, SliceRewriteError> {
    if !ctx.long_term_ref_pics_present {
        return Ok(0);
    }
    if u32::from(ctx.orig_num_lt_rps_sps) > MAX_SPS_LT_REFS {
        return Err(SliceRewriteError::InvalidRefPicSet);
    }
    let orig_num_lt_sps = if ctx.orig_num_lt_rps_sps > 0 {
        r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?
    } else {
        0
    };
    let orig_num_lt_pics = r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?;
    let total = orig_num_lt_sps.saturating_add(orig_num_lt_pics);
    if total > MAX_SPS_LT_REFS {
        return Err(SliceRewriteError::InvalidRefPicSet);
    }

    let lt_idx_bits = ceil_log2(u32::from(ctx.orig_num_lt_rps_sps));
    let mut inline_entries = [InlineLtEntry {
        poc_lsb: 0,
        used: false,
        msb_present: false,
        msb_cycle_delta: 0,
        msb_cycle: None,
    }; MAX_SPS_LT_REFS as usize];
    let mut inline_len = 0usize;
    let mut inline_prev_cycle = 0u32;

    for i in 0..total {
        let is_sps = i < orig_num_lt_sps;
        let (poc_lsb, used) = if is_sps {
            if lt_idx_bits > 0 && !r.try_skip_bits(lt_idx_bits) {
                return Err(SliceRewriteError::TruncatedHeader);
            }
            (0, false)
        } else {
            let lsb = r
                .try_read_bits(ctx.poc_bits)
                .ok_or(SliceRewriteError::TruncatedHeader)?;
            let u = r.try_read_u1().ok_or(SliceRewriteError::TruncatedHeader)? != 0;
            (lsb, u)
        };
        let msb_present = r.try_read_u1().ok_or(SliceRewriteError::TruncatedHeader)? != 0;
        let msb_cycle_delta = if msb_present {
            r.try_read_ue().ok_or(SliceRewriteError::TruncatedHeader)?
        } else {
            0
        };
        if !is_sps {
            // H.265 Eq. 7-46: `DeltaPocMsbCycleLt` accumulator resets at `i == num_long_term_sps`.
            let msb_cycle = if msb_present {
                let c = inline_prev_cycle
                    .checked_add(msb_cycle_delta)
                    .ok_or(SliceRewriteError::InvalidRefPicSet)?;
                inline_prev_cycle = c;
                Some(c)
            } else {
                None
            };
            inline_entries[inline_len] = InlineLtEntry {
                poc_lsb,
                used,
                msb_present,
                msb_cycle_delta,
                msb_cycle,
            };
            inline_len += 1;
        }
    }

    if orig_num_lt_sps == 0 {
        return Ok(copy_inline_lt_entries(
            w,
            ctx.poc_bits,
            &inline_entries[..inline_len],
        ));
    }
    Ok(write_synthesized_lt_rps(
        w,
        ctx,
        hint,
        &inline_entries[..inline_len],
    ))
}

fn copy_inline_lt_entries(w: &mut BitWriter, poc_bits: u32, entries: &[InlineLtEntry]) -> u32 {
    w.write_ue(entries.len() as u32);
    let mut lt_curr = 0u32;
    for entry in entries {
        w.write_bits(entry.poc_lsb, poc_bits);
        w.write_u1(u32::from(entry.used));
        w.write_u1(u32::from(entry.msb_present));
        if entry.msb_present {
            w.write_ue(entry.msb_cycle_delta);
        }
        if entry.used {
            lt_curr += 1;
        }
    }
    lt_curr
}

fn collect_ordered_lt_refs(
    ctx: &HevcSliceContext,
    hint: Option<&SliceHint>,
) -> ([HevcRefPic; MAX_HEVC_REFS], usize) {
    let mut ordered = [HevcRefPic {
        pic_order_cnt: 0,
        flags: 0,
    }; MAX_HEVC_REFS];
    let mut ordered_len = 0usize;
    let mut seen = [false; MAX_HEVC_REFS];

    if let Some(h) = hint {
        for list in &h.ref_pic_list {
            for &idx in list {
                let idx = usize::from(idx);
                if idx < MAX_HEVC_REFS
                    && !seen[idx]
                    && let Some(rf) = ctx.refs[idx]
                    && (rf.flags & REF_INVALID) == 0
                    && (rf.flags & REF_LONG_TERM) != 0
                {
                    seen[idx] = true;
                    ordered[ordered_len] = rf;
                    ordered_len += 1;
                }
            }
        }
    }
    for (idx, slot) in ctx.refs.into_iter().enumerate() {
        if !seen[idx]
            && let Some(rf) = slot
            && (rf.flags & REF_INVALID) == 0
            && (rf.flags & REF_LONG_TERM) != 0
        {
            seen[idx] = true;
            ordered[ordered_len] = rf;
            ordered_len += 1;
        }
    }
    (ordered, ordered_len)
}

fn poc_lsb_collides_in_dpb(ctx: &HevcSliceContext, lsb_mask: u32, target_poc: i32) -> bool {
    let target_lsb = (target_poc as u32) & lsb_mask;
    if ((ctx.curr_poc as u32) & lsb_mask) == target_lsb && ctx.curr_poc != target_poc {
        return true;
    }
    ctx.refs.into_iter().flatten().any(|rf| {
        (rf.flags & REF_INVALID) == 0
            && rf.pic_order_cnt != target_poc
            && ((rf.pic_order_cnt as u32) & lsb_mask) == target_lsb
    })
}

fn write_synthesized_lt_rps(
    w: &mut BitWriter,
    ctx: &HevcSliceContext,
    hint: Option<&SliceHint>,
    inline_entries: &[InlineLtEntry],
) -> u32 {
    let max_poc_lsb = 1i64 << ctx.poc_bits;
    let lsb_mask = (max_poc_lsb - 1) as u32;
    let curr_msb = i64::from(ctx.curr_poc).div_euclid(max_poc_lsb);
    let (ordered, ordered_len) = collect_ordered_lt_refs(ctx, hint);

    // Match explicit inline entries in their original slice-header order so SPS-sourced LT entries
    // come first (`0..num_long_term_sps`) followed by inline entries in exact original order.
    let mut is_inline = [false; MAX_HEVC_REFS];
    let mut inline_matched = [HevcRefPic {
        pic_order_cnt: 0,
        flags: 0,
    }; MAX_HEVC_REFS];
    let mut inline_matched_len = 0usize;
    for entry in inline_entries {
        let pos = (0..ordered_len).find(|&i| {
            !is_inline[i]
                && ((ordered[i].pic_order_cnt as u32) & lsb_mask) == entry.poc_lsb
                && ((ordered[i].flags & REF_LT_CURR) != 0) == entry.used
                && entry.msb_cycle.is_none_or(|c| {
                    curr_msb - i64::from(ordered[i].pic_order_cnt).div_euclid(max_poc_lsb)
                        == i64::from(c)
                })
        });
        if let Some(i) = pos {
            is_inline[i] = true;
            inline_matched[inline_matched_len] = ordered[i];
            inline_matched_len += 1;
        }
    }

    let mut emitted = [HevcRefPic {
        pic_order_cnt: 0,
        flags: 0,
    }; MAX_HEVC_REFS];
    let mut emitted_len = 0usize;
    for i in 0..ordered_len {
        if !is_inline[i] {
            emitted[emitted_len] = ordered[i];
            emitted_len += 1;
        }
    }
    emitted[emitted_len..(emitted_len + inline_matched_len)]
        .copy_from_slice(&inline_matched[..inline_matched_len]);
    emitted_len += inline_matched_len;

    let mut collides = [false; MAX_HEVC_REFS];
    let mut cycles = [None; MAX_HEVC_REFS];
    for i in 0..emitted_len {
        let rf = emitted[i];
        collides[i] = poc_lsb_collides_in_dpb(ctx, lsb_mask, rf.pic_order_cnt);
        let lt_msb = i64::from(rf.pic_order_cnt).div_euclid(max_poc_lsb);
        cycles[i] = u32::try_from(curr_msb - lt_msb).ok();
    }

    w.write_ue(emitted_len as u32);
    let mut prev_cycle = 0u32;
    let mut lt_curr = 0u32;
    for i in 0..emitted_len {
        let rf = emitted[i];
        let poc_lsb = (rf.pic_order_cnt as u32) & lsb_mask;
        let used = (rf.flags & REF_LT_CURR) != 0;

        w.write_bits(poc_lsb, ctx.poc_bits);
        w.write_u1(u32::from(used));
        let blocks_later_collision = cycles[i].is_some_and(|c| {
            ((i + 1)..emitted_len).any(|j| collides[j] && cycles[j].is_some_and(|lc| lc < c))
        });
        if let Some(cycle_u32) = cycles[i]
            && cycle_u32 >= prev_cycle
            && (collides[i] || !blocks_later_collision)
        {
            w.write_u1(1); // delta_poc_msb_present_flag
            w.write_ue(cycle_u32 - prev_cycle);
            prev_cycle = cycle_u32;
        } else {
            w.write_u1(0);
        }
        if used {
            lt_curr += 1;
        }
    }
    lt_curr
}
