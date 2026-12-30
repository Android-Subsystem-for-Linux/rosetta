//! 16 KiB 宿主跨 4 KiB 边界慢路径的 Rust 传输助手（由 `shim_soft_mmu_trampoline` 调用）：
//! 校验 P0/P1 两页 4 KiB PTE 有效权限、写前无竞态探针（`ldxrb`/`stxrb`）、执行传输并按精确顺序
//! 提交目标寄存器与预/后索引基址写回，失败时返回 0 并写入精确故障 guest EA 到 `Frame.soft_mmu_ea`。
mod structure;

use crate::{
    runtime::{asm, memory::subpage::SubpageTable},
    soft_mmu::{
        DecodedCrossDesc, PTE_EFF_R, PTE_EFF_W, SoftMmuContext, SoftMmuCrossDesc, SoftMmuExt,
        SoftMmuNormalDesc, SoftMmuOp, TargetSlot,
    },
    state::Frame,
};
use structure::{apply_structure_load, gather_structure_store};

/// 由 `shim_soft_mmu_trampoline` 调用的跨 4 KiB 传输入口。
/// 返回 `4` 表示传输与寄存器/写回已完整提交（跳至 `.Lret + 4`）；
/// 返回 `0` 表示任一页权限缺失、未驻留、越界或信号故障（无副作用跳回 `.Lret` 触发 `BRK`）。
///
/// # Safety
/// 调用方为 `shim_soft_mmu_trampoline`：`frame` 指向活跃执行帧，`ctx` 指向宿主栈上 16B 对齐的
/// `SoftMmuContext`，当前线程已安装同步信号处置并持有执行许可。
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn shim_helper_soft_mmu_cross(
    frame: *mut Frame,
    ctx: *mut SoftMmuContext,
    guest_ea: u64,
    desc_raw: u64,
) -> u64 {
    // SAFETY: 遵循跳板入口契约，`frame` 与 `ctx` 在本次调用期间独占且对齐。
    let frame = unsafe { &mut *frame };
    // SAFETY: 同上。
    let ctx = unsafe { &mut *ctx };
    let Some(decoded) = SoftMmuCrossDesc(desc_raw).decode() else {
        return 0;
    };
    let (is_store, total_bytes) = match decoded {
        DecodedCrossDesc::Normal(desc) => {
            let elem = 1usize << desc.size_log2;
            let bytes = match desc.op {
                SoftMmuOp::GprLoad
                | SoftMmuOp::GprStore
                | SoftMmuOp::SimdLoad
                | SoftMmuOp::SimdStore => elem,
                SoftMmuOp::GprLoadPair
                | SoftMmuOp::GprStorePair
                | SoftMmuOp::SimdLoadPair
                | SoftMmuOp::SimdStorePair => elem * 2,
                SoftMmuOp::X87ExtLoad | SoftMmuOp::X87ExtStore => 10,
                SoftMmuOp::SimdStructure => return 0,
            };
            (desc.op.is_store(), bytes)
        }
        DecodedCrossDesc::Structure(desc) => {
            let load = (desc.word & (1 << 22)) != 0;
            (!load, usize::from(desc.total_bytes))
        }
    };
    if total_bytes == 0 || total_bytes > 64 {
        return 0;
    }
    let Some((host0, p0_len, p1_ea, host1, p1_len)) =
        resolve_two_pages(frame, guest_ea, total_bytes, is_store)
    else {
        return 0;
    };
    let mut buf = [0u8; 64];
    if !is_store {
        // SAFETY: `host0` 已通过 PTE 有效读权限验证，同步信号处置已安装。
        if let Err(fault_host) = unsafe { asm::source_copy(&mut buf[..p0_len], host0) } {
            frame.soft_mmu_ea = fault_guest_ea(guest_ea, host0, p0_len, fault_host);
            return 0;
        }
        if p1_len != 0 {
            // SAFETY: `host1` 已通过 PTE 有效读权限验证，同步信号处置已安装。
            if let Err(fault_host) =
                unsafe { asm::source_copy(&mut buf[p0_len..total_bytes], host1) }
            {
                frame.soft_mmu_ea = fault_guest_ea(p1_ea, host1, p1_len, fault_host);
                return 0;
            }
        }
        commit_load(frame, ctx, guest_ea, decoded, &buf[..total_bytes]);
        // 跨 4 KiB 慢路径统一补 Acquire 屏障，覆盖全部 x64 TSO 读路径且不影响 A64 语义。
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        return 4;
    }
    // Store：先在任何基址写回之前收集源字节，再对 P0 与 P1 无竞态预探针，确保故障零副作用。
    gather_store(frame, ctx, decoded, &mut buf[..total_bytes]);
    // SAFETY: `host0` 已通过 PTE 有效写权限验证，无竞态探针捕获截断文件 SIGBUS/竞态。
    if let Err(fault_host) = unsafe { asm::probe_write_u8(host0) } {
        frame.soft_mmu_ea = fault_guest_ea(guest_ea, host0, p0_len, fault_host);
        return 0;
    }
    if p1_len != 0 {
        // SAFETY: `host1` 已通过 PTE 有效写权限验证。
        if let Err(fault_host) = unsafe { asm::probe_write_u8(host1) } {
            frame.soft_mmu_ea = fault_guest_ea(p1_ea, host1, p1_len, fault_host);
            return 0;
        }
    }
    // 跨 4 KiB 慢路径写前统一补 Release 屏障，确保先前访存先于两页写入对其他核可见。
    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
    // SAFETY: P0/P1 均已预探针可写且信号处置已安装。
    if let Err(fault_host) = unsafe { asm::guest_write(host0, &buf[..p0_len]) } {
        frame.soft_mmu_ea = fault_guest_ea(guest_ea, host0, p0_len, fault_host);
        return 0;
    }
    if p1_len != 0 {
        // SAFETY: 同上。
        if let Err(fault_host) = unsafe { asm::guest_write(host1, &buf[p0_len..total_bytes]) } {
            frame.soft_mmu_ea = fault_guest_ea(p1_ea, host1, p1_len, fault_host);
            return 0;
        }
    }
    commit_store_writeback(frame, ctx, guest_ea, decoded);
    4
}

fn resolve_two_pages(
    frame: &mut Frame,
    guest_ea: u64,
    total_bytes: usize,
    is_store: bool,
) -> Option<(u64, usize, u64, u64, usize)> {
    let required = if is_store { PTE_EFF_W } else { PTE_EFF_R };
    let window_size = frame.window_size;
    let Some(end_ea) = guest_ea.checked_add(total_bytes as u64) else {
        frame.soft_mmu_ea = guest_ea;
        return None;
    };
    if guest_ea >= window_size {
        frame.soft_mmu_ea = guest_ea;
        return None;
    }
    let p0_off = (guest_ea & 4095) as usize;
    let p0_len = (4096 - p0_off).min(total_bytes);
    let p1_len = total_bytes - p0_len;
    let p1_ea = guest_ea + p0_len as u64;
    // SAFETY: `frame.page_table` 指向本地址空间存活的平坦 PTE 表（覆盖 `window_size`）。
    let Some(pte0) = (unsafe { SubpageTable::read_raw(frame.page_table, window_size, guest_ea) })
    else {
        frame.soft_mmu_ea = guest_ea;
        return None;
    };
    let host0 = if pte0 == 0 {
        frame.window_base.wrapping_add(guest_ea)
    } else if pte0 & required == 0 {
        frame.soft_mmu_ea = guest_ea;
        return None;
    } else {
        SubpageTable::translate_host(frame.window_base, guest_ea, pte0)
    };
    if p1_len == 0 {
        return Some((host0, p0_len, p1_ea, 0, 0));
    }
    let p0_fault = || {
        if pte0 != 0 {
            return false;
        }
        // P0 走 `PTE == 0` 主窗口快路时，若 P1 将失败则先探针 P0 以保持先 P0 后 P1 的精确故障顺序。
        if is_store {
            // SAFETY: 同步信号 fixup 已安装，`host0` 位于活主窗口内。
            unsafe { asm::probe_write_u8(host0) }.is_err()
        } else {
            let mut probe = [0u8; 1];
            // SAFETY: 同上。
            unsafe { asm::source_copy(&mut probe, host0) }.is_err()
        }
    };
    if end_ea > window_size {
        frame.soft_mmu_ea = if p0_fault() { guest_ea } else { p1_ea };
        return None;
    }
    // SAFETY: 同上。
    let Some(pte1) = (unsafe { SubpageTable::read_raw(frame.page_table, window_size, p1_ea) })
    else {
        frame.soft_mmu_ea = if p0_fault() { guest_ea } else { p1_ea };
        return None;
    };
    let host1 = if pte1 == 0 {
        frame.window_base.wrapping_add(p1_ea)
    } else if pte1 & required == 0 {
        frame.soft_mmu_ea = if p0_fault() { guest_ea } else { p1_ea };
        return None;
    } else {
        SubpageTable::translate_host(frame.window_base, p1_ea, pte1)
    };
    Some((host0, p0_len, p1_ea, host1, p1_len))
}

#[inline]
fn fault_guest_ea(base_ea: u64, host_base: u64, len: usize, fault_host: u64) -> u64 {
    if fault_host >= host_base && fault_host < host_base + len as u64 {
        base_ea + (fault_host - host_base)
    } else {
        base_ea
    }
}

fn commit_load(
    frame: &mut Frame,
    ctx: &mut SoftMmuContext,
    guest_ea: u64,
    decoded: DecodedCrossDesc,
    bytes: &[u8],
) {
    match decoded {
        DecodedCrossDesc::Normal(desc) => {
            apply_normal_writeback(frame, ctx, guest_ea, desc);
            let elem = 1usize << desc.size_log2;
            match desc.op {
                SoftMmuOp::GprLoad => {
                    let value = decode_gpr_load(&bytes[..elem], desc.ext);
                    write_gpr_slot(frame, ctx, desc.target0, value, elem);
                }
                SoftMmuOp::GprLoadPair => {
                    let v0 = decode_gpr_load(&bytes[..elem], desc.ext);
                    let v1 = decode_gpr_load(&bytes[elem..2 * elem], desc.ext);
                    write_gpr_slot(frame, ctx, desc.target0, v0, elem);
                    write_gpr_slot(frame, ctx, desc.target1, v1, elem);
                }
                SoftMmuOp::SimdLoad => {
                    let mut q = [0u8; 16];
                    q[..elem].copy_from_slice(&bytes[..elem]);
                    write_simd_slot(ctx, desc.target0, q);
                }
                SoftMmuOp::SimdLoadPair => {
                    let mut q0 = [0u8; 16];
                    let mut q1 = [0u8; 16];
                    q0[..elem].copy_from_slice(&bytes[..elem]);
                    q1[..elem].copy_from_slice(&bytes[elem..2 * elem]);
                    write_simd_slot(ctx, desc.target0, q0);
                    write_simd_slot(ctx, desc.target1, q1);
                }
                SoftMmuOp::X87ExtLoad => {
                    let lo = u64::from_le_bytes(bytes[..8].try_into().expect("8B mantissa"));
                    let hi = u64::from(u16::from_le_bytes(
                        bytes[8..10].try_into().expect("2B exponent"),
                    ));
                    write_gpr_slot(frame, ctx, desc.target0, lo, 8);
                    write_gpr_slot(frame, ctx, desc.target1, hi, 8);
                }
                _ => {}
            }
        }
        DecodedCrossDesc::Structure(desc) => {
            if desc.has_writeback {
                let new_base = guest_ea.wrapping_add(frame.soft_mmu_val[0]);
                write_gpr_slot(frame, ctx, desc.wb_target, new_base, 8);
            }
            apply_structure_load(ctx, desc, bytes);
        }
    }
}

fn gather_store(frame: &Frame, ctx: &SoftMmuContext, decoded: DecodedCrossDesc, out: &mut [u8]) {
    match decoded {
        DecodedCrossDesc::Normal(desc) => {
            let elem = 1usize << desc.size_log2;
            match desc.op {
                SoftMmuOp::GprStore => {
                    let v = read_gpr_slot(frame, ctx, desc.target0).to_le_bytes();
                    out[..elem].copy_from_slice(&v[..elem]);
                }
                SoftMmuOp::GprStorePair => {
                    let v0 = read_gpr_slot(frame, ctx, desc.target0).to_le_bytes();
                    let v1 = read_gpr_slot(frame, ctx, desc.target1).to_le_bytes();
                    out[..elem].copy_from_slice(&v0[..elem]);
                    out[elem..2 * elem].copy_from_slice(&v1[..elem]);
                }
                SoftMmuOp::SimdStore => {
                    let q = read_simd_slot(ctx, desc.target0);
                    out[..elem].copy_from_slice(&q[..elem]);
                }
                SoftMmuOp::SimdStorePair => {
                    let q0 = read_simd_slot(ctx, desc.target0);
                    let q1 = read_simd_slot(ctx, desc.target1);
                    out[..elem].copy_from_slice(&q0[..elem]);
                    out[elem..2 * elem].copy_from_slice(&q1[..elem]);
                }
                SoftMmuOp::X87ExtStore => {
                    let lo = read_gpr_slot(frame, ctx, desc.target0).to_le_bytes();
                    let hi = (read_gpr_slot(frame, ctx, desc.target1) as u16).to_le_bytes();
                    out[..8].copy_from_slice(&lo);
                    out[8..10].copy_from_slice(&hi);
                }
                _ => {}
            }
        }
        DecodedCrossDesc::Structure(desc) => {
            gather_structure_store(ctx, desc, out);
        }
    }
}

fn commit_store_writeback(
    frame: &mut Frame,
    ctx: &mut SoftMmuContext,
    guest_ea: u64,
    decoded: DecodedCrossDesc,
) {
    match decoded {
        DecodedCrossDesc::Normal(desc) => apply_normal_writeback(frame, ctx, guest_ea, desc),
        DecodedCrossDesc::Structure(desc) => {
            if desc.has_writeback {
                let new_base = guest_ea.wrapping_add(frame.soft_mmu_val[0]);
                write_gpr_slot(frame, ctx, desc.wb_target, new_base, 8);
            }
        }
    }
}

fn apply_normal_writeback(
    frame: &mut Frame,
    ctx: &mut SoftMmuContext,
    guest_ea: u64,
    desc: SoftMmuNormalDesc,
) {
    if desc.wb_target == TargetSlot::None {
        return;
    }
    let mut new_base = if desc.wb_is_pre {
        guest_ea
    } else {
        guest_ea.wrapping_add_signed(i64::from(desc.wb_delta))
    };
    if desc.wb_wrap32 {
        new_base = u64::from(new_base as u32);
    }
    write_gpr_slot(frame, ctx, desc.wb_target, new_base, 8);
}

fn decode_gpr_load(bytes: &[u8], ext: SoftMmuExt) -> u64 {
    let mut raw = [0u8; 8];
    raw[..bytes.len()].copy_from_slice(bytes);
    let unsigned = u64::from_le_bytes(raw);
    match ext {
        SoftMmuExt::Zero64 => unsigned,
        SoftMmuExt::Zero32 => u64::from(unsigned as u32),
        SoftMmuExt::Sign32 => match bytes.len() {
            1 => u64::from((unsigned as i8 as i32) as u32),
            2 => u64::from((unsigned as i16 as i32) as u32),
            _ => u64::from(unsigned as u32),
        },
        SoftMmuExt::Sign64 => match bytes.len() {
            1 => (unsigned as i8 as i64) as u64,
            2 => (unsigned as i16 as i64) as u64,
            4 => (unsigned as i32 as i64) as u64,
            _ => unsigned,
        },
    }
}

fn read_gpr_slot(frame: &Frame, ctx: &SoftMmuContext, slot: TargetSlot) -> u64 {
    match slot {
        TargetSlot::HwGpr(n) => ctx.gpr[usize::from(n)],
        TargetSlot::Zero | TargetSlot::None => 0,
        TargetSlot::FrameGpr(n) => frame.gpr[usize::from(n)],
        TargetSlot::Sp => ctx.guest_sp,
        TargetSlot::VectorLane { vector, lane } => {
            let off = usize::from(lane) * 8;
            u64::from_le_bytes(
                ctx.q[usize::from(vector)][off..off + 8]
                    .try_into()
                    .expect("8B"),
            )
        }
        TargetSlot::X64Partial(n) => ctx.gpr[usize::from(n)],
        TargetSlot::X64HighByte(n) => (ctx.gpr[usize::from(n)] >> 8) & 0xff,
        TargetSlot::SoftMmuVal0 => frame.soft_mmu_val[0],
        TargetSlot::SimdQ(q) => {
            u64::from_le_bytes(ctx.q[usize::from(q)][..8].try_into().expect("8B"))
        }
    }
}

fn write_gpr_slot(
    frame: &mut Frame,
    ctx: &mut SoftMmuContext,
    slot: TargetSlot,
    value: u64,
    width_bytes: usize,
) {
    match slot {
        TargetSlot::HwGpr(n) => ctx.gpr[usize::from(n)] = value,
        TargetSlot::Zero | TargetSlot::None => {}
        TargetSlot::FrameGpr(n) => frame.gpr[usize::from(n)] = value,
        TargetSlot::Sp => ctx.guest_sp = value,
        TargetSlot::VectorLane { vector, lane } => {
            let off = usize::from(lane) * 8;
            ctx.q[usize::from(vector)][off..off + 8].copy_from_slice(&value.to_le_bytes());
        }
        TargetSlot::X64Partial(n) => {
            let reg = &mut ctx.gpr[usize::from(n)];
            match width_bytes {
                1 => *reg = (*reg & !0xff) | (value & 0xff),
                2 => *reg = (*reg & !0xffff) | (value & 0xffff),
                4 => *reg = u64::from(value as u32),
                _ => *reg = value,
            }
        }
        TargetSlot::X64HighByte(n) => {
            let reg = &mut ctx.gpr[usize::from(n)];
            *reg = (*reg & !0xff00) | ((value & 0xff) << 8);
        }
        TargetSlot::SoftMmuVal0 => frame.soft_mmu_val[0] = value,
        TargetSlot::SimdQ(q) => {
            let mut slot_q = [0u8; 16];
            slot_q[..8].copy_from_slice(&value.to_le_bytes());
            ctx.q[usize::from(q)] = slot_q;
        }
    }
}

fn read_simd_slot(ctx: &SoftMmuContext, slot: TargetSlot) -> [u8; 16] {
    match slot {
        TargetSlot::SimdQ(q) => ctx.q[usize::from(q)],
        _ => [0u8; 16],
    }
}

fn write_simd_slot(ctx: &mut SoftMmuContext, slot: TargetSlot, value: [u8; 16]) {
    if let TargetSlot::SimdQ(q) = slot {
        ctx.q[usize::from(q)] = value;
    }
}
