//! x87/MMX 与 MXCSR 在 Box64 表示与公开状态之间的转换。转换只用整数运算：
//! xta64 运行在 guest 的 A64 FPCR 下，不能受其舍入模式影响，也不能改写 FPSR 的
//! 累积标志。栈为空的常见情形只搬控制字与 MMX 槽；栈非空时才逐寄存器转换。

use crate::ffi::box64::{fpu_ld_t, x64emu_s};
use asl_abi_shim::ExecutionFloatingPoint;
use core::cell::Cell;

const TAGS_ALL_EMPTY: u16 = 0xffff;
const NAN: u64 = 0x7ff0_0000_0000_0000;

// `Cell<bool>` 无析构，const 初始化不注册 TLS 析构器，信号处理器可安全写回。
thread_local! {
    static FPU_LD_DIRTY: Cell<bool> = const { Cell::new(true) };
}

/// 标记本线程的 `x64emu_t.fpu_ld` 可能含有非零缓存引用，下次导出须清零。
pub fn mark_fpu_ld_dirty() {
    FPU_LD_DIRTY.set(true);
}

/// 将 `emu` 的 x87/MMX/MXCSR 导入公开状态，返回入场时是否满足 `FTW == 0xffff` 且全部
/// MMX 寄存器全零（即调用方可在 `ExecutionStateView.flags` 置 `EXECUTION_VIEW_ZERO_X87`）。
///
/// # Safety
///
/// `emu` 必须指向有效的 x64emu_t；`floating` 必须是本线程本次执行的公开状态。
pub unsafe fn import(
    emu: *mut x64emu_s,
    floating: &mut ExecutionFloatingPoint,
    values_are_zero: &mut bool,
) -> bool {
    // SAFETY: 调用方保证 `emu` 指向有效的 x64emu_t；所有读取都是普通字段。
    unsafe {
        let top = (*emu).top & 7;
        let tags = (*emu).fpu_tags as u16;
        let status = ((*emu).sw.x16 & !0x3800) | ((top as u16) << 11);
        floating.status = (floating.status & 0xffff_0000_0000_0000)
            | (*emu).cw.x16 as u64
            | ((status as u64) << 16)
            | ((tags as u64) << 32);
        floating.mxcsr = (*emu).mxcsr.x32;
        if tags != TAGS_ALL_EMPTY {
            import_stack(emu, floating);
            *values_are_zero = false;
            return false;
        }
        let mut mmx_or = 0u64;
        for index in 0..8 {
            mmx_or |= (*emu).mmx[index].q;
        }
        if mmx_or == 0 {
            if !*values_are_zero {
                floating.values = [[0; 16]; 8];
                *values_are_zero = true;
            }
            return true;
        }
        for (index, value) in floating.values.iter_mut().enumerate() {
            value[..8].copy_from_slice(&(*emu).mmx[index].q.to_ne_bytes());
            value[8..].fill(0);
        }
        *values_are_zero = false;
        false
    }
}

/// # Safety
///
/// 同 [`import`]；`floating` 由同一个执行线程写入。
pub unsafe fn export(
    emu: *mut x64emu_s,
    floating: &ExecutionFloatingPoint,
    was_zero: bool,
    values_are_zero: Option<&mut bool>,
) {
    // SAFETY: 同 `import`；写入的都是 x64emu_t 的普通字段。
    unsafe {
        let tags = (floating.status >> 32) as u16;
        (*emu).top = ((floating.status >> 27) & 7) as u32;
        (*emu).cw.x16 = floating.status as u16;
        (*emu).sw.x16 = (floating.status >> 16) as u16;
        (*emu).fpu_tags = tags as u64;
        (*emu).mxcsr.x32 = floating.mxcsr;
        if tags != TAGS_ALL_EMPTY {
            export_stack(emu, floating);
            FPU_LD_DIRTY.set(true);
            if let Some(zero) = values_are_zero {
                *zero = false;
            }
            return;
        }
        (*emu).fpu_stack = 0;
        let mut all_or = 0u64;
        for value in &floating.values {
            all_or |= u64::from_ne_bytes(value[..8].try_into().unwrap());
            all_or |= u64::from_ne_bytes(value[8..].try_into().unwrap());
        }
        if let Some(zero) = values_are_zero {
            *zero = all_or == 0;
        }
        if was_zero && all_or == 0 && !FPU_LD_DIRTY.get() {
            return;
        }
        for (index, value) in floating.values.iter().enumerate() {
            (*emu).mmx[index].q = u64::from_ne_bytes(value[..8].try_into().unwrap());
            (*emu).fpu_ld[index].uref = 0;
        }
        FPU_LD_DIRTY.set(false);
    }
}

unsafe fn import_stack(emu: *const x64emu_s, floating: &mut ExecutionFloatingPoint) {
    // SAFETY: `emu` 有效；栈顶与物理槽的映射与 Box64 的 `Run` 约定一致。
    unsafe {
        let top = (*emu).top & 7;
        let stack = 8 - top as usize;
        for (index, value) in floating.values.iter_mut().enumerate() {
            value.fill(0);
            if index >= stack {
                value[..8].copy_from_slice(&(*emu).mmx[index].q.to_ne_bytes());
                continue;
            }
            let physical = ((top as usize) + index) & 7;
            let cached = core::ptr::addr_of!((*emu).fpu_ld[physical]);
            let uref = cached_field(cached);
            if uref != 0 && uref == (*emu).x87[physical].q {
                write_extended(cached_value(cached), value);
            } else {
                double_to_extended((*emu).x87[physical].q, value);
            }
        }
    }
}

unsafe fn export_stack(emu: *mut x64emu_s, floating: &ExecutionFloatingPoint) {
    // SAFETY: 同 `import_stack`；只写 x64emu_t 的 x87/MMX 槽。
    unsafe {
        let top = ((floating.status >> 27) & 7) as usize;
        let tags = (floating.status >> 32) as u16;
        let used = (0..8)
            .filter(|index| ((tags >> (index * 2)) & 3) != 3)
            .count();
        (*emu).fpu_stack = used as libc::c_int;
        let stack = 8 - top;
        for (index, value) in floating.values.iter().enumerate() {
            if index >= stack {
                (*emu).mmx[index].q = u64::from_ne_bytes(value[..8].try_into().unwrap());
                (*emu).fpu_ld[index].uref = 0;
                continue;
            }
            let physical = (top + index) & 7;
            let binary64 = extended_to_double(value);
            (*emu).x87[physical].q = binary64;
            let cached = core::ptr::addr_of_mut!((*emu).fpu_ld[physical]);
            set_cached_value(cached, value);
            core::ptr::write_unaligned(core::ptr::addr_of_mut!((*cached).uref), binary64);
        }
    }
}

/// Box64 的 `fpu_ld_t.ld.l`：低 8 字节与高 2 字节的 80 位扩展精度值。
fn write_extended(value: (u64, u16), out: &mut [u8; 16]) {
    out[..8].copy_from_slice(&value.0.to_ne_bytes());
    out[8..10].copy_from_slice(&value.1.to_ne_bytes());
}

/// `fpu_ld_t` 是 packed，字段只能按值读取。
unsafe fn cached_field(cached: *const fpu_ld_t) -> u64 {
    // SAFETY: `cached` 指向 x64emu_t 中的 fpu_ld 槽；字段未对齐，使用 unaligned 读。
    unsafe { core::ptr::read_unaligned(core::ptr::addr_of!((*cached).uref)) }
}

unsafe fn cached_value(cached: *const fpu_ld_t) -> (u64, u16) {
    // SAFETY: 同 `cached_field`；`ld.l` 是 80 位值的存储视图。
    unsafe {
        (
            core::ptr::read_unaligned(core::ptr::addr_of!((*cached).ld.l.lower)),
            core::ptr::read_unaligned(core::ptr::addr_of!((*cached).ld.l.upper)),
        )
    }
}

unsafe fn set_cached_value(cached: *mut fpu_ld_t, value: &[u8; 16]) {
    // SAFETY: 同 `cached_value`，目标字段可写。
    unsafe {
        core::ptr::write_unaligned(
            core::ptr::addr_of_mut!((*cached).ld.l.lower),
            u64::from_ne_bytes(value[..8].try_into().unwrap()),
        );
        core::ptr::write_unaligned(
            core::ptr::addr_of_mut!((*cached).ld.l.upper),
            u16::from_ne_bytes(value[8..10].try_into().unwrap()),
        );
    }
}

fn double_to_extended(bits: u64, out: &mut [u8; 16]) {
    let sign = ((bits >> 63) as u16) << 15;
    let exponent = (bits >> 52) & 0x7ff;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let (biased, significand) = if exponent == 0x7ff {
        (0x7fff, 0x8000_0000_0000_0000 | (fraction << 11))
    } else if exponent == 0 {
        if fraction == 0 {
            (0, 0)
        } else {
            let highest = 63 - fraction.leading_zeros();
            (
                (highest as i32 - 1074 + 16383) as u16,
                fraction << (63 - highest),
            )
        }
    } else {
        (
            (exponent as i32 - 1023 + 16383) as u16,
            0x8000_0000_0000_0000 | (fraction << 11),
        )
    };
    out[..8].copy_from_slice(&significand.to_ne_bytes());
    out[8..10].copy_from_slice(&(biased | sign).to_ne_bytes());
}

/// 截去的低位按就近偶数舍入；进位溢出到上一位时自然进入下一个指数。
fn round_shifted(value: u64, shift: u32) -> u64 {
    if shift == 0 {
        return value;
    }
    if shift > 64 {
        return 0;
    }
    let result = if shift == 64 { 0 } else { value >> shift };
    let rest = if shift == 64 {
        value
    } else {
        value & ((1u64 << shift) - 1)
    };
    let half = 1u64 << (shift - 1);
    if rest > half || (rest == half && (result & 1) != 0) {
        result + 1
    } else {
        result
    }
}

fn extended_to_double(value: &[u8; 16]) -> u64 {
    let significand = u64::from_ne_bytes(value[..8].try_into().unwrap());
    let sign_exponent = u16::from_ne_bytes(value[8..10].try_into().unwrap());
    let sign = ((sign_exponent & 0x8000) as u64) << 48;
    let exponent = (sign_exponent & 0x7fff) as i32;
    if exponent == 0x7fff {
        let fraction = significand & 0x7fff_ffff_ffff_ffff;
        let mut payload = fraction >> 11;
        // 只在低位有载荷的 NaN 仍须是 NaN。
        if fraction != 0 && payload == 0 {
            payload = 1;
        }
        return sign | NAN | payload;
    }
    if significand == 0 {
        return sign;
    }
    // 值为 significand × 2^(exponent - 16383 - 63)；伪非规格数的指数按 1 计。
    let normalized = if exponent != 0 { exponent } else { 1 };
    let leading = significand.leading_zeros() as i32;
    let significand = significand << leading;
    let biased = normalized - leading - 16383 + 1023;
    if biased >= 0x7ff {
        return sign | NAN;
    }
    if biased > 0 {
        return sign | (((biased as u64 - 1) << 52) + round_shifted(significand, 11));
    }
    sign | round_shifted(significand, (12 - biased) as u32)
}
