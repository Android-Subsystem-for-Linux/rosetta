//! 块内 x87 `f64` 寄存器缓存（`d20..d27`）的入口守卫、热点指令发射与规范 80 位刷回。
use super::{cache::X87RunPlan, cache_sim::CacheSim, *};
use crate::recovery::X87CacheState;

/// 将 8 位槽掩码展开为 16 位 2-bit FTW 掩码（位 `r` 为 1 -> 位 `2r, 2r+1` 均为 1）。
const fn expand_mask_2bit(mask: u8) -> u16 {
    let mut out = 0u16;
    let mut r = 0u32;
    while r < 8 {
        if (mask >> r) & 1 != 0 {
            out |= 0b11u16 << (r * 2);
        }
        r += 1;
    }
    out
}

/// 将 8 位槽掩码展开为 16 位偶数位掩码（位 `r` 为 1 -> 位 `2r` 为 1），用于检测 `FTW != 0b11`。
const fn expand_mask_even(mask: u8) -> u16 {
    let mut out = 0u16;
    let mut r = 0u32;
    while r < 8 {
        if (mask >> r) & 1 != 0 {
            out |= 1u16 << (r * 2);
        }
        r += 1;
    }
    out
}

impl Compiler {
    pub(super) fn x87_cache_set_recovery(&mut self, state: X87CacheState) {
        if state.is_empty() {
            self.x87_cache_clear_recovery();
        } else {
            self.recovery_base.x87_cache = Some(state);
            self.sync_recovery_base();
        }
    }

    pub(super) fn x87_cache_clear_recovery(&mut self) {
        if self.recovery_base.x87_cache.is_some() {
            self.recovery_base.x87_cache = None;
            self.sync_recovery_base();
        }
    }

    /// 缓存段入口守卫：单次校验 FCW(PC=0/2, RC=0, 全屏蔽)、MXCSR.RC=0、可选 `x22==0`、全段所需槽位 FTW，
    /// 并将段内初读槽精确转 `f64` 载入 `d20..d27`。任一条件不满足则直跳 `slow_run`。
    pub(super) fn x87_cache_emit_entry_guard(&mut self, plan: &X87RunPlan, slow_run: DynamicLabel) {
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64
            ; mov w17, 0x0d3f
            ; and w16, w25, w17
            ; cmp w16, 0x003f
        );
        self.x87_b_cond(1, slow_run);
        self.load64(16, Frame::MXCSR);
        dynasm!(self.code; .arch aarch64; tst w16, 0x6000);
        self.x87_b_cond(1, slow_run);
        if plan.need_clean_deferred {
            self.x87_cbnz(22, true, slow_run);
        }
        if (plan.need_empty_mask | plan.need_nonempty_mask | plan.need_load_mask) == 0 {
            return;
        }
        dynasm!(self.code; .arch aarch64
            ; ubfx x26, x25, 27, 3
            ; ubfx x16, x25, 32, 16
            ; orr w16, w16, w16, lsl 16
            ; add w17, w26, w26
            ; lsr w16, w16, w17
        );
        let empty_2bit = expand_mask_2bit(plan.need_empty_mask);
        if empty_2bit != 0 {
            self.constant(17, u64::from(empty_2bit));
            dynasm!(self.code; .arch aarch64
                ; and w23, w16, w17
                ; cmp w23, w17
            );
            self.x87_b_cond(1, slow_run);
        }
        let nonempty_even = expand_mask_even(plan.need_nonempty_mask);
        if nonempty_even != 0 {
            self.constant(17, u64::from(nonempty_even));
            dynasm!(self.code; .arch aarch64
                ; and w23, w16, w16, lsr 1
                ; tst w23, w17
            );
            self.x87_b_cond(1, slow_run);
        }
        for r in 0..8usize {
            if (plan.need_load_mask >> r) & 1 == 0 {
                continue;
            }
            self.x87_cache_phys_from_entry(23, r);
            self.x87_slot_addr(17, 23);
            dynasm!(self.code; .arch aarch64
                ; ldp x16, x24, [x17]
                ; uxth w24, w24
            );
            self.x87_ext80_to_f64(16, 24, 20 + r as u8, 17, slow_run);
        }
    }

    /// 由 `x26 = entry_top` 计算 `(entry_top + r) & 7` 存入 `dst`。
    fn x87_cache_phys_from_entry(&mut self, dst: u8, r: usize) {
        if r == 0 {
            dynasm!(self.code; .arch aarch64; mov X(dst), x26);
        } else {
            dynasm!(self.code; .arch aarch64
                ; add XSP(dst), x26, r as u32
                ; and XSP(dst), X(dst), 7
            );
        }
    }

    pub(super) fn x87_cache_emit_op(
        &mut self,
        instruction: &Instruction,
        op: X87Operation,
        sim: &mut CacheSim,
    ) -> Result<(), CompileError> {
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        match op {
            X87Operation::Load { source } => self.x87_cache_emit_load(instruction, source, sim)?,
            X87Operation::Store { destination, .. } => {
                self.x87_cache_emit_store(instruction, destination, sim)?;
            }
            X87Operation::StoreInteger {
                address,
                width,
                truncate,
                ..
            } => self.x87_cache_emit_store_integer(instruction, address, width, truncate, sim)?,
            X87Operation::Binary {
                kind,
                destination,
                source,
                ..
            } => self.x87_cache_emit_binary(instruction, kind, destination, source, sim)?,
            X87Operation::SquareRoot => {
                let d = sim.reg_of_slot(sim.slot_of(0));
                dynasm!(self.code; .arch aarch64; fsqrt d16, D(d));
                self.x87_cache_commit_pc0(d);
            }
            X87Operation::Compare { other, result, .. } => {
                self.x87_cache_emit_compare(instruction, other, result, sim)?;
            }
            X87Operation::Exchange { .. } | X87Operation::Free { .. } => {}
            X87Operation::Sign { absolute } => {
                let d = sim.reg_of_slot(sim.slot_of(0));
                if absolute {
                    dynasm!(self.code; .arch aarch64; fabs D(d), D(d));
                } else {
                    dynasm!(self.code; .arch aarch64; fneg D(d), D(d));
                }
            }
            _ => unreachable!("filtered by is_cacheable_x87"),
        }
        let ok = sim.step(&op);
        debug_assert!(ok, "pre-planned cached x87 op must succeed");
        self.x87_cache_set_recovery(sim.snapshot());
        self.checkpoint(next_pc, 0, false);
        Ok(())
    }

    pub(super) fn x87_emit_interleaved_op(
        &mut self,
        instruction: &Instruction,
        dead: bool,
    ) -> Result<(), CompileError> {
        self.x64_flags_dead = dead;
        if !dead {
            self.x64_publish_deferred(&instruction.operation);
        }
        self.emit(instruction)?;
        self.x64_flags_dead = false;
        if !Self::x64_keeps_nzcv(&instruction.operation) {
            self.known_flags = None;
        }
        if dead {
            self.known_flags = None;
            self.known_plain_rotate = false;
            self.known_shift = None;
            self.known_preserved_carry = false;
        }
        let keeps = Self::x64_keeps_deferred(&instruction.operation) || dead;
        if !matches!(&instruction.operation, Operation::X64Shift { .. }) && !keeps {
            self.known_shift = None;
        }
        if !matches!(
            &instruction.operation,
            Operation::X64Unary {
                kind: UnaryKind::Inc | UnaryKind::Dec,
                ..
            }
        ) && !keeps
        {
            self.known_preserved_carry = false;
        }
        if !keeps {
            self.x64_deferred_dirty = true;
        }
        Ok(())
    }

    fn x87_cache_emit_load(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        let dst_d = sim.reg_of_slot(sim.slot_of(-1));
        match source {
            X87Source::Stack(idx) => {
                let src_d = sim.reg_of_slot(sim.slot_of(i32::from(idx & 7)));
                dynasm!(self.code; .arch aarch64; fmov D(dst_d), D(src_d));
            }
            X87Source::Constant(X87Constant::Zero) => {
                dynasm!(self.code; .arch aarch64; fmov D(dst_d), xzr);
            }
            X87Source::Constant(X87Constant::One) => {
                // FMOV Dd, #1.0 (imm8 = 0x70)
                self.code.push_u32(0x1e6e_1000 | u32::from(dst_d));
            }
            X87Source::Memory {
                address,
                width: X87Width::Single,
            } => {
                self.x64_load_source(instruction, address, Width::Word, 23)?;
                dynasm!(self.code; .arch aarch64
                    ; fmov s16, w23
                    ; fcvt D(dst_d), s16
                );
            }
            X87Source::Memory {
                address,
                width: X87Width::Double,
            } => {
                self.x64_load_source(instruction, address, Width::Double, 23)?;
                dynasm!(self.code; .arch aarch64; fmov D(dst_d), x23);
            }
            X87Source::IntegerMemory { address, width } => {
                self.x64_load_source(instruction, address, width, 23)?;
                if width == Width::Half {
                    dynasm!(self.code; .arch aarch64; sxth w23, w23);
                }
                dynasm!(self.code; .arch aarch64; scvtf D(dst_d), w23);
            }
            _ => unreachable!("filtered by is_cacheable_x87"),
        }
        Ok(())
    }

    fn x87_cache_emit_store(
        &mut self,
        instruction: &Instruction,
        destination: X87Destination,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        let top_d = sim.reg_of_slot(sim.slot_of(0));
        match destination {
            X87Destination::Stack(idx) => {
                let idx = idx & 7;
                if idx != 0 {
                    let dst_d = sim.reg_of_slot(sim.slot_of(i32::from(idx)));
                    dynasm!(self.code; .arch aarch64; fmov D(dst_d), D(top_d));
                }
            }
            X87Destination::Memory { address, width } => {
                let store_width = match width {
                    X87Width::Single => Width::Word,
                    X87Width::Double => Width::Double,
                    X87Width::Extended => unreachable!("filtered by is_cacheable_x87"),
                };
                if width == X87Width::Single {
                    dynasm!(self.code; .arch aarch64
                        ; fcvt s16, D(top_d)
                        ; fmov w23, s16
                    );
                } else {
                    dynasm!(self.code; .arch aarch64; fmov x23, D(top_d));
                }
                self.x64_store_scratch(instruction, address, store_width, 23)?;
            }
        }
        Ok(())
    }

    pub(super) fn x87_cache_load_src_reg(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
        sim: &CacheSim,
    ) -> Result<u8, CompileError> {
        Ok(match source {
            X87Source::Stack(idx) => sim.reg_of_slot(sim.slot_of(i32::from(idx & 7))),
            X87Source::Memory {
                address,
                width: X87Width::Single,
            } => {
                self.x64_load_source(instruction, address, Width::Word, 23)?;
                dynasm!(self.code; .arch aarch64; fmov s17, w23; fcvt d17, s17);
                17
            }
            X87Source::Memory {
                address,
                width: X87Width::Double,
            } => {
                self.x64_load_source(instruction, address, Width::Double, 23)?;
                dynasm!(self.code; .arch aarch64; fmov d17, x23);
                17
            }
            X87Source::IntegerMemory { address, width } => {
                self.x64_load_source(instruction, address, width, 23)?;
                if width == Width::Half {
                    dynasm!(self.code; .arch aarch64; sxth w23, w23);
                }
                dynasm!(self.code; .arch aarch64; scvtf d17, w23);
                17
            }
            _ => unreachable!("filtered by is_cacheable_x87"),
        })
    }

    fn x87_cache_emit_binary(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        destination: u8,
        source: X87Source,
        sim: &CacheSim,
    ) -> Result<(), CompileError> {
        let dst_d = sim.reg_of_slot(sim.slot_of(i32::from(destination & 7)));
        let src_d = self.x87_cache_load_src_reg(instruction, source, sim)?;
        match kind {
            X87Binary::Add => dynasm!(self.code; .arch aarch64; fadd d16, D(dst_d), D(src_d)),
            X87Binary::Subtract => {
                dynasm!(self.code; .arch aarch64; fsub d16, D(dst_d), D(src_d));
            }
            X87Binary::ReverseSubtract => {
                dynasm!(self.code; .arch aarch64; fsub d16, D(src_d), D(dst_d));
            }
            X87Binary::Multiply => {
                dynasm!(self.code; .arch aarch64; fmul d16, D(dst_d), D(src_d));
            }
            X87Binary::Divide => {
                dynasm!(self.code; .arch aarch64; fdiv d16, D(dst_d), D(src_d));
            }
            X87Binary::ReverseDivide => {
                dynasm!(self.code; .arch aarch64; fdiv d16, D(src_d), D(dst_d));
            }
        }
        self.x87_cache_commit_pc0(dst_d);
        Ok(())
    }

    /// 将 `X87CacheState` 完整物化回 `Frame.x87` 与 `Frame.x87_status`：
    /// 刷回全程不修改 `d20..d27` 与 `Frame.x87_status`（直至末尾单条 `str x25` 提交），
    /// 保证在末尾 `str x25` 之前任意字被打断均由 `X87CacheState::recover` 幂等重建。
    pub(in crate::backend::control::x64) fn x87_cache_emit_flush(&mut self, state: X87CacheState) {
        if state.is_empty() {
            return;
        }
        self.load64(25, Frame::X87_STATUS);
        if state.clear_c1 {
            dynasm!(self.code; .arch aarch64; and x25, x25, !0x0200_0000_u64);
        }
        let needs_top = state.empty_mask != 0 || state.dirty_regs != 0 || state.push_delta != 0;
        if needs_top {
            dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        }
        for r in 0..8usize {
            if (state.empty_mask >> r) & 1 != 0 {
                self.x87_cache_phys_from_entry(24, r);
                self.x87_set_tag_const(25, 24, 3, 16, 17);
            }
        }
        for r in 0..8usize {
            let nibble = (state.dirty_regs >> (r * 4)) & 0xf;
            if nibble == 0 {
                continue;
            }
            let d_reg = (19 + nibble) as u8;
            self.x87_f64_to_ext80(d_reg);
            self.x87_cache_phys_from_entry(17, r);
            dynasm!(self.code; .arch aarch64
                ; add x17, x28, x17, lsl 4
                ; add x17, x17, Frame::X87
                ; stp x23, x24, [x17]
            );
            self.x87_cache_phys_from_entry(23, r);
            dynasm!(self.code; .arch aarch64
                ; add x17, x23, x23
                ; add x17, x17, 32
                ; mov x24, 3
                ; lsl x24, x24, x17
                ; bic x25, x25, x24
                ; lsl x16, x16, x17
                ; orr x25, x25, x16
            );
        }
        if state.push_delta != 0 {
            let delta = (8 - i32::from(state.push_delta)).rem_euclid(8) as u32;
            dynasm!(self.code; .arch aarch64
                ; add x16, x26, delta
                ; bfi x25, x16, 27, 3
            );
        }
        self.store64(25, Frame::X87_STATUS);
    }

    /// IEEE 754 `f64` (`D(d_reg)`) -> 规范 80 位 `(x23=sig, x24=exp, x16=tag)`，破坏 `x17`；
    /// 与 `recovery::x87::f64_bits_to_ext80` 全域逐位一致（正常/零/次正规/Inf/NaN）。
    fn x87_f64_to_ext80(&mut self, d_reg: u8) {
        let special = self.code.new_dynamic_label();
        let exp_zero = self.code.new_dynamic_label();
        let is_zero = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64
            ; fmov x23, D(d_reg)
            ; ubfx x16, x23, 52, 11
            ; sub x17, x16, 1
            ; cmp x17, 2046
        );
        self.x87_b_cond(2, special);
        dynasm!(self.code; .arch aarch64
            ; lsr x24, x23, 63
            ; lsl x24, x24, 15
            ; add w16, w16, 3, lsl 12
            ; add w16, w16, 0xc00
            ; orr w24, w24, w16
            ; lsl x23, x23, 11
            ; orr x23, x23, 0x8000_0000_0000_0000
            ; mov x16, xzr
            ; b =>done
            ; =>special
        );
        self.x87_cbz(16, true, exp_zero);
        dynasm!(self.code; .arch aarch64
            ; lsr x24, x23, 63
            ; lsl x24, x24, 15
            ; orr w24, w24, 0x7fff
            ; lsl x17, x23, 12
            ; lsl x23, x23, 11
            ; orr x23, x23, 0x8000_0000_0000_0000
            ; cmp x17, 0
            ; orr x16, x23, 0x4000_0000_0000_0000
            ; csel x23, x16, x23, ne
            ; mov x16, 2
            ; b =>done
            ; =>exp_zero
            ; and x17, x23, 0x000f_ffff_ffff_ffff
        );
        self.x87_cbz(17, true, is_zero);
        dynasm!(self.code; .arch aarch64
            ; lsr x24, x23, 63
            ; lsl x24, x24, 15
            ; clz x16, x17
            ; lsl x23, x17, x16
            ; mov w17, 15372
            ; sub w17, w17, w16
            ; orr w24, w24, w17
            ; mov x16, xzr
            ; b =>done
            ; =>is_zero
            ; lsr x24, x23, 48
            ; mov x23, xzr
            ; mov x16, 1
            ; =>done
        );
    }
}
