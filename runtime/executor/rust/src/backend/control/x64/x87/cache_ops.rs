//! 块内 x87 寄存器缓存的 Phase 2.5 扩展操作：`FSQRT`、`FIST`/`FISTP`/`FISTTP`、
//! `FCOM*`/`FUCOM*`/`FCOMI*`/`FUCOMI*`/`FTST`、`FNSTSW AX` 与 `PC=0`（24 位单精度）提交。
use super::cache_sim::CacheSim;
use super::*;

impl Compiler {
    /// 将 `d16` 中算术/平方根结果按当前 `FCW.PC` 提交至目标缓存槽 `D(dst_d)`：
    /// `PC=2`（bit 9 == 1）直接单指令 `fmov` 提交，`PC=0`（bit 9 == 0）先 `fcvt s16 -> d16`
    /// 按 24 位单精度舍入后单指令提交。提交前 `D(dst_d)` 保持原值，保证逐字精确恢复。
    pub(super) fn x87_cache_commit_pc0(&mut self, dst_d: u8) {
        let commit = self.code.new_dynamic_label();
        let fcw_hi = Frame::X87_STATUS + 1;
        dynasm!(self.code; .arch aarch64
            ; ldrb w16, [x28, fcw_hi]
            ; tbnz w16, 1, =>commit
            ; fcvt s16, d16
            ; fcvt d16, s16
            ; =>commit
            ; fmov D(dst_d), d16
        );
    }

    /// 缓存段内 `FIST`/`FISTP`/`FISTTP`（`i16`/`i32`）：先转 64 位整数 `x23`，无分支核对
    /// 非 NaN 且落入目标有符号范围，否则写入 x86 整数不确定值 `0x8000` / `0x8000_0000`。
    pub(super) fn x87_cache_emit_store_integer(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        truncate: bool,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        let top_d = sim.reg_of_slot(sim.slot_of(0));
        if truncate {
            dynasm!(self.code; .arch aarch64; fcvtzs x23, D(top_d));
        } else {
            dynasm!(self.code; .arch aarch64; fcvtns x23, D(top_d));
        }
        let indefinite = match width {
            Width::Half => {
                dynasm!(self.code; .arch aarch64; sxth x16, w23);
                0x8000_u64
            }
            Width::Word => {
                dynasm!(self.code; .arch aarch64; sxtw x16, w23);
                0x8000_0000_u64
            }
            _ => unreachable!("filtered by is_cacheable_x87"),
        };
        dynasm!(self.code; .arch aarch64
            ; fcmp D(top_d), D(top_d)
            ; ccmp x16, x23, 0, vc
        );
        self.constant(16, indefinite);
        dynasm!(self.code; .arch aarch64; csel w23, w23, w16, eq);
        self.x64_store_scratch(instruction, address, width, 23)
    }

    /// 缓存段内 `FCOM*`/`FUCOM*`/`FICOM*`/`FTST`/`FCOMI*`/`FUCOMI*`：
    /// - `Status`：直接更新 `Frame.x87_status` 的 `C0/C1/C2/C3`（不动 `entry_top` 与 `FTW`）；
    /// - `Rflags`：在入口守卫保证 `x22 == 0` 下直接更新 `Frame.flags` 的 `ZF/PF/CF`。
    ///
    /// 两者均以末尾单条 `str x24` 提交，不扩展 `X87CacheState` 且不碰共享影子寄存器 `x25/x26`。
    pub(super) fn x87_cache_emit_compare(
        &mut self,
        instruction: &Instruction,
        other: X87Source,
        result: X87CompareResult,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        let st0_d = sim.reg_of_slot(sim.slot_of(0));
        match other {
            X87Source::Constant(X87Constant::Zero) => {
                dynasm!(self.code; .arch aarch64; fcmp D(st0_d), 0.0);
            }
            _ => {
                let src_d = self.x87_cache_load_src_reg(instruction, other, sim)?;
                dynasm!(self.code; .arch aarch64; fcmp D(st0_d), D(src_d));
            }
        }
        match result {
            X87CompareResult::Status => {
                dynasm!(self.code; .arch aarch64
                    ; mov w16, wzr
                    ; mov w17, 0x0100_0000
                    ; csel w16, w17, w16, mi
                    ; mov w17, 0x4000_0000
                    ; csel w16, w17, w16, eq
                    ; mov w17, 0x4500_0000
                    ; csel w16, w17, w16, vs
                );
                self.load64(24, Frame::X87_STATUS);
                self.constant(17, 0x4700_0000);
                dynasm!(self.code; .arch aarch64
                    ; bic x24, x24, x17
                    ; orr x24, x24, x16
                );
                self.store64(24, Frame::X87_STATUS);
            }
            X87CompareResult::Rflags => {
                dynasm!(self.code; .arch aarch64
                    ; mov w16, wzr
                    ; mov w17, 0x01
                    ; csel w16, w17, w16, mi
                    ; mov w17, 0x40
                    ; csel w16, w17, w16, eq
                    ; mov w17, 0x45
                    ; csel w16, w17, w16, vs
                );
                self.load64(24, Frame::FLAGS);
                dynasm!(self.code; .arch aarch64
                    ; mov w17, 0x45
                    ; bic x24, x24, x17
                    ; orr x24, x24, x16
                );
                self.store64(24, Frame::FLAGS);
                self.known_flags = None;
            }
        }
        Ok(())
    }

    /// 缓存段内 `FNSTSW AX`：读 `Frame.x87_status`（已含实时 `C0/C2/C3`），按静态 `clear_c1`
    /// 与 `push_delta` 合成精确实时 `FSW` 写入 `AX`，不修改 `Frame.x87_status`。
    pub(super) fn x87_cache_emit_fp_status(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        self.load64(16, Frame::X87_STATUS);
        if sim.clear_c1() {
            dynasm!(self.code; .arch aarch64; and x16, x16, !0x0200_0000_u64);
        }
        if sim.push_delta() != 0 {
            let delta = (8 - i32::from(sim.push_delta())).rem_euclid(8) as u32;
            dynasm!(self.code; .arch aarch64
                ; ubfx x17, x16, 27, 3
                ; add x17, x17, delta
                ; bfi x16, x17, 27, 3
            );
        }
        dynasm!(self.code; .arch aarch64; lsr x16, x16, 16);
        self.write(destination, 16, Width::Half)?;
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }
}
