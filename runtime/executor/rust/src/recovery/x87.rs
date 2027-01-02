//! x87 内联快路径多存储提交与块内 `f64` 寄存器缓存的前滚/冷恢复。
use super::{Frame, NativeState, RecoveryError};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Completion {
    /// 单槽提交：`Frame.x87[slot]`（`sig` 在 `sig_reg`、`exp` 低 16 位在 `exp_reg`、高 6 字节清零）
    /// 与 `Frame.x87_status`（`status_reg`）。
    WriteSlot {
        slot_reg: u8,
        sig_reg: u8,
        exp_reg: u8,
        status_reg: u8,
    },
    /// `FXCH` 双槽交换提交：`Frame.x87[slot0]` <- `q18`，`Frame.x87[slot1]` <- `q17`，
    /// `Frame.x87_status` <- `status_reg`。
    SwapSlots {
        slot0_reg: u8,
        slot1_reg: u8,
        status_reg: u8,
    },
    /// `FCOMI`/`FUCOMI` 标志 + 可选弹栈状态提交：`Frame.flags` <- `flags_reg`，
    /// `Frame.deferred = [0; 4]`，`Frame.x87_status` <- `status_reg`（若非空）。
    FlagsAndStatus {
        flags_reg: u8,
        status_reg: Option<u8>,
    },
}

/// 块内 x87 `f64` 寄存器缓存（`d20..d27`）的冷恢复快照。
/// 缓存段运行期间 `Frame.x87_status` 与未改写槽保留入口值，任一同步访存故障或异步中断
/// 均按此记录从 `native.q[20..27]` 物化精确 80 位槽、FTW、TOP 与 C1。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct X87CacheState {
    /// 相对入口 `TOP` 的净压栈增量：`new_top = (entry_top - push_delta) & 7`。
    pub push_delta: i8,
    /// 位 `r`（相对入口 `TOP` 的槽偏移 `0..7`）为 1 表示对应槽已变 `TAG_EMPTY`。
    pub empty_mask: u8,
    /// 为 true 时清除 `FSW.C1`（bit 25）。
    pub clear_c1: bool,
    /// 8×4 bit 脏槽来源映射：nibble `r` 为 `0` 表示保持入口原槽不动，
    /// `1..=8` 表示从 `native.q[19 + nibble]` 低 64 位 IEEE `f64` 转 80 位写回槽 `(entry_top + r) & 7`。
    pub dirty_regs: u32,
}

impl X87CacheState {
    pub const fn is_empty(self) -> bool {
        self.push_delta == 0 && self.empty_mask == 0 && !self.clear_c1 && self.dirty_regs == 0
    }

    pub(super) fn recover(
        self,
        native: &NativeState,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        let entry_top = ((result.x87_status >> 27) & 7) as usize;
        if self.clear_c1 {
            result.x87_status &= !(1u64 << 25);
        }
        for r in 0..8usize {
            if (self.empty_mask >> r) & 1 != 0 {
                let phys = (entry_top + r) & 7;
                let shift = 32 + phys * 2;
                result.x87_status |= 3u64 << shift;
            }
        }
        for r in 0..8usize {
            let nibble = ((self.dirty_regs >> (r * 4)) & 0xf) as usize;
            if nibble == 0 {
                continue;
            }
            if nibble > 8 {
                return Err(RecoveryError::Register);
            }
            let bits = u64::from_le_bytes(native.q[19 + nibble][..8].try_into().unwrap());
            let (sig, exp, tag) = f64_bits_to_ext80(bits);
            let phys = (entry_top + r) & 7;
            let slot = &mut result.x87[phys];
            *slot = [0; 16];
            slot[..8].copy_from_slice(&sig.to_le_bytes());
            slot[8..10].copy_from_slice(&exp.to_le_bytes());
            let shift = 32 + phys * 2;
            result.x87_status = (result.x87_status & !(3u64 << shift)) | (tag << shift);
        }
        if self.push_delta != 0 {
            let new_top = (entry_top as i32 - i32::from(self.push_delta)).rem_euclid(8) as u64;
            result.x87_status = (result.x87_status & !0x3800_0000) | (new_top << 27);
        }
        Ok(())
    }
}

/// IEEE 754 `f64` 位模式转 80 位 x87 `(sig, exp, tag)`（与 `helpers::x87_convert::from_f64_bits` 一致）。
fn f64_bits_to_ext80(raw: u64) -> (u64, u16, u64) {
    let sign_bit = ((raw >> 63) as u16) << 15;
    let exp = ((raw >> 52) & 0x7ff) as u32;
    let frac = raw & 0x000f_ffff_ffff_ffff;
    if exp == 0 {
        if frac == 0 {
            return (0, sign_bit, 1);
        }
        let lz = frac.leading_zeros();
        let sig = frac << lz;
        let ext_exp = ((63 - lz) + 15309) as u16;
        return (sig, sign_bit | ext_exp, 0);
    }
    if exp == 0x7ff {
        let mut sig = (0x0010_0000_0000_0000 | frac) << 11;
        if frac != 0 {
            sig |= 1u64 << 62;
        }
        return (sig, sign_bit | 0x7fff, 2);
    }
    let sig = (0x0010_0000_0000_0000 | frac) << 11;
    let ext_exp = (exp + 15360) as u16;
    (sig, sign_bit | ext_exp, 0)
}

impl X87Completion {
    pub(super) fn recover(
        self,
        native: &NativeState,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        let read_gpr = |register: u8| -> Result<u64, RecoveryError> {
            native
                .gpr
                .get(usize::from(register))
                .copied()
                .ok_or(RecoveryError::Register)
        };
        match self {
            Self::WriteSlot {
                slot_reg,
                sig_reg,
                exp_reg,
                status_reg,
            } => {
                let phys = (read_gpr(slot_reg)? & 7) as usize;
                let sig = read_gpr(sig_reg)?;
                let exp = read_gpr(exp_reg)? as u16;
                let status = read_gpr(status_reg)?;
                let slot = &mut result.x87[phys];
                *slot = [0; 16];
                slot[..8].copy_from_slice(&sig.to_le_bytes());
                slot[8..10].copy_from_slice(&exp.to_le_bytes());
                result.x87_status = status;
            }
            Self::SwapSlots {
                slot0_reg,
                slot1_reg,
                status_reg,
            } => {
                let p0 = (read_gpr(slot0_reg)? & 7) as usize;
                let p1 = (read_gpr(slot1_reg)? & 7) as usize;
                let status = read_gpr(status_reg)?;
                result.x87[p0] = native.q[18];
                result.x87[p1] = native.q[17];
                result.x87_status = status;
            }
            Self::FlagsAndStatus {
                flags_reg,
                status_reg,
            } => {
                result.flags = read_gpr(flags_reg)?;
                result.deferred = [0; 4];
                if let Some(status_reg) = status_reg {
                    result.x87_status = read_gpr(status_reg)?;
                }
            }
        }
        Ok(())
    }
}
