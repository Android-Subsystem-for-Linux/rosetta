//! x87 二元算术（`FADD`/`FSUB*`/`FMUL`/`FDIV*`）内联 A64 硬件双精度快路径：
//! 仅在 `x64_fast_nan && X64FastRound::Native` 且运行期 `FCW=(PC=2, RC=0, 全屏蔽)`、`MXCSR.RC=0`、
//! 输入输出均位于无双舍入 53 位正常域（`2 <= exp64 <= 2046`）或精确零时生效，其余一律落冷桩精确 80 位 Helper。
use super::*;

impl Compiler {
    pub(super) fn x87_binary(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        destination: u8,
        source: X87Source,
        pop: bool,
    ) -> Result<(), CompileError> {
        if matches!(source, X87Source::Constant(_)) {
            return Err(CompileError::Unsupported("x87 arithmetic constant source"));
        }
        let Some(source_code) = self.x87_capture_source(instruction, source)? else {
            return Ok(());
        };
        let packed = x87::encode_binary(kind, destination, source_code, pop);
        let inline_supported = self.x64_fast_nan
            && self.x64_fast_round == crate::target::X64FastRound::Native
            && matches!(
                source,
                X87Source::Stack(_)
                    | X87Source::Memory {
                        width: X87Width::Single | X87Width::Double,
                        ..
                    }
                    | X87Source::IntegerMemory {
                        width: Width::Half | Width::Word,
                        ..
                    }
            );
        if !inline_supported {
            self.constant(25, packed);
            self.emit_x87_helper_call(instruction, HelperId::X87Binary);
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            return Ok(());
        }
        self.known_flags = None;
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Binary,
            25,
            packed,
            done,
            Some(next_pc),
        );
        self.x87_binary_guards_and_load(destination, source, fallback);
        self.x87_binary_compute_and_commit(instruction, kind, pop, fallback);
        self.code.dynamic_label(done);
        Ok(())
    }

    fn x87_binary_guards_and_load(
        &mut self,
        destination: u8,
        source: X87Source,
        fallback: DynamicLabel,
    ) {
        // 守卫 1：FCW 为 53 位精度（PC=2）、RN-even（RC=0）、6 异常全屏蔽。
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64
            ; mov w17, 0x0f3f
            ; and w16, w25, w17
            ; cmp w16, 0x023f
        );
        self.x87_b_cond(1, fallback);
        // 守卫 2：宿主 FPCR 舍入模式为 RN-even（由 MXCSR[14:13] 同步）。
        self.load64(16, Frame::MXCSR);
        dynasm!(self.code; .arch aarch64; tst w16, 0x6000);
        self.x87_b_cond(1, fallback);
        // 加载 ST(destination) -> d16，物理槽号保持在 x26。
        dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        let dst = u32::from(destination & 7);
        if dst != 0 {
            dynasm!(self.code; .arch aarch64
                ; add x26, x26, dst
                ; and x26, x26, 7
            );
        }
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        self.x87_slot_addr(17, 26);
        dynasm!(self.code; .arch aarch64
            ; ldp x16, x24, [x17]
            ; uxth w24, w24
        );
        self.x87_ext80_to_f64(16, 24, 16, 17, fallback);
        self.x87_binary_load_source(source, fallback);
    }

    /// 加载 source -> d17（全部回退分支之前保持 x23 原值不变）。
    fn x87_binary_load_source(&mut self, source: X87Source, fallback: DynamicLabel) {
        match source {
            X87Source::Stack(src_idx) => {
                dynasm!(self.code; .arch aarch64; ubfx x24, x25, 27, 3);
                let src = u32::from(src_idx & 7);
                if src != 0 {
                    dynasm!(self.code; .arch aarch64
                        ; add x24, x24, src
                        ; and x24, x24, 7
                    );
                }
                self.x87_read_tag(16, 17, 25, 24);
                dynasm!(self.code; .arch aarch64; cmp x16, 3);
                self.x87_b_cond(0, fallback);
                self.x87_slot_addr(17, 24);
                dynasm!(self.code; .arch aarch64
                    ; ldp x16, x24, [x17]
                    ; uxth w24, w24
                );
                self.x87_ext80_to_f64(16, 24, 17, 17, fallback);
            }
            X87Source::Memory {
                width: X87Width::Single,
                ..
            } => {
                let ok = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64
                    ; ubfx w16, w23, 23, 8
                    ; cmp w16, 255
                );
                self.x87_b_cond(0, fallback);
                self.x87_cbnz(16, false, ok);
                dynasm!(self.code; .arch aarch64; tst w23, 0x7fff_ffff);
                self.x87_b_cond(1, fallback);
                dynasm!(self.code; .arch aarch64
                    ; =>ok
                    ; fmov s17, w23
                    ; fcvt d17, s17
                );
            }
            X87Source::Memory {
                width: X87Width::Double,
                ..
            } => {
                let ok = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64
                    ; ubfx x16, x23, 52, 11
                    ; cmp x16, 2047
                );
                self.x87_b_cond(0, fallback);
                self.x87_cbnz(16, true, ok);
                dynasm!(self.code; .arch aarch64; lsl x17, x23, 1);
                self.x87_cbnz(17, true, fallback);
                dynasm!(self.code; .arch aarch64
                    ; =>ok
                    ; fmov d17, x23
                );
            }
            X87Source::IntegerMemory {
                width: Width::Half, ..
            } => {
                dynasm!(self.code; .arch aarch64
                    ; sxth w16, w23
                    ; scvtf d17, w16
                );
            }
            X87Source::IntegerMemory {
                width: Width::Word, ..
            } => {
                dynasm!(self.code; .arch aarch64; scvtf d17, w23);
            }
            _ => unreachable!("filtered before inline binary"),
        }
    }

    /// 将 `(sig_reg, exp_reg)` 精确转为 `f64` 存入 `D(dst_d)`；非 53 位精确数或超出 `f64` 正常域则回退。
    pub(super) fn x87_ext80_to_f64(
        &mut self,
        sig_reg: u8,
        exp_reg: u8,
        dst_d: u8,
        tmp_reg: u8,
        fallback: DynamicLabel,
    ) {
        let is_zero = self.code.new_dynamic_label();
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; tst X(sig_reg), 0x7ff);
        self.x87_b_cond(1, fallback); // 低 11 位非零 => 真 64 位尾数，回退 80 位精确路径
        dynasm!(self.code; .arch aarch64; and WSP(tmp_reg), W(exp_reg), 0x7fff);
        self.x87_cbz(tmp_reg, false, is_zero);
        self.x87_tbz(sig_reg, 63, fallback); // 非规格化 / unnormal
        dynasm!(self.code; .arch aarch64
            ; sub WSP(tmp_reg), WSP(tmp_reg), 3, lsl 12
            ; sub WSP(tmp_reg), WSP(tmp_reg), 0xc01
            ; cmp WSP(tmp_reg), 2046
        );
        self.x87_b_cond(2, fallback); // B.HS => 超出 [1, 2046]
        dynasm!(self.code; .arch aarch64
            ; add WSP(tmp_reg), WSP(tmp_reg), 1
            ; ubfx X(sig_reg), X(sig_reg), 11, 52
            ; orr X(sig_reg), X(sig_reg), X(tmp_reg), lsl 52
            ; and XSP(tmp_reg), X(exp_reg), 0x8000
            ; orr X(sig_reg), X(sig_reg), X(tmp_reg), lsl 48
            ; fmov D(dst_d), X(sig_reg)
            ; b =>ready
            ; =>is_zero
        );
        self.x87_cbnz(sig_reg, true, fallback); // 80 位非规格化 => DE
        dynasm!(self.code; .arch aarch64
            ; lsl X(tmp_reg), X(exp_reg), 48
            ; fmov D(dst_d), X(tmp_reg)
            ; =>ready
        );
    }

    fn x87_binary_compute_and_commit(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        pop: bool,
        fallback: DynamicLabel,
    ) {
        match kind {
            X87Binary::Divide => {
                dynasm!(self.code; .arch aarch64; fmov x16, d17; lsl x16, x16, 1);
                self.x87_cbz(16, true, fallback);
            }
            X87Binary::ReverseDivide => {
                dynasm!(self.code; .arch aarch64; fmov x16, d16; lsl x16, x16, 1);
                self.x87_cbz(16, true, fallback);
            }
            _ => {}
        }
        match kind {
            X87Binary::Add => dynasm!(self.code; .arch aarch64; fadd d18, d16, d17),
            X87Binary::Subtract => dynasm!(self.code; .arch aarch64; fsub d18, d16, d17),
            X87Binary::ReverseSubtract => dynasm!(self.code; .arch aarch64; fsub d18, d17, d16),
            X87Binary::Multiply => dynasm!(self.code; .arch aarch64; fmul d18, d16, d17),
            X87Binary::Divide => dynasm!(self.code; .arch aarch64; fdiv d18, d16, d17),
            X87Binary::ReverseDivide => dynasm!(self.code; .arch aarch64; fdiv d18, d17, d16),
        }
        let zero_or_fallback = self.code.new_dynamic_label();
        let exact_zero = self.code.new_dynamic_label();
        let finish_pop = self.code.new_dynamic_label();
        // 要求结果落在 [2, 2046]，彻底排除 f64 次正规边界双舍入与溢出/NaN。
        dynasm!(self.code; .arch aarch64
            ; fmov x24, d18
            ; ubfx x16, x24, 52, 11
            ; sub x17, x16, 2
            ; cmp x17, 2045
        );
        self.x87_b_cond(2, zero_or_fallback);
        dynasm!(self.code; .arch aarch64
            ; lsr x17, x24, 63
            ; lsl x17, x17, 15
            ; add w16, w16, 3, lsl 12
            ; add w16, w16, 0xc00
            ; orr w17, w17, w16
            ; lsl x23, x24, 11
            ; orr x23, x23, 0x8000_0000_0000_0000
            ; mov x24, x17
            ; and x25, x25, !0x0200_0000_u64
        );
        self.x87_set_tag_const(25, 26, 0, 16, 17);
        dynasm!(self.code; .arch aarch64; b =>finish_pop; =>zero_or_fallback);
        self.x87_cbnz(16, true, fallback); // exp64 == 1 或 2047 => 回退
        dynasm!(self.code; .arch aarch64; lsl x17, x24, 1);
        self.x87_cbnz(17, true, fallback); // f64 subnormal => 回退
        self.x87_binary_check_exact_zero(kind, exact_zero, fallback);
        dynasm!(self.code; .arch aarch64
            ; =>exact_zero
            ; lsr x24, x24, 48
            ; mov x23, xzr
            ; and x25, x25, !0x0200_0000_u64
        );
        self.x87_set_tag_const(25, 26, 1, 16, 17);
        self.code.dynamic_label(finish_pop);
        if pop {
            self.x87_pop_status(25, 16, 17);
        }
        self.x87_commit_slot(instruction, 26, 23, 24, 25, 17);
    }

    /// 校验零结果确为精确零（排除下溢清零及 `FPCR.FZ=1` 次正规冲刷）。
    fn x87_binary_check_exact_zero(
        &mut self,
        kind: X87Binary,
        exact_zero: DynamicLabel,
        fallback: DynamicLabel,
    ) {
        match kind {
            X87Binary::Multiply => {
                dynasm!(self.code; .arch aarch64; fmov x16, d16; lsl x16, x16, 1);
                self.x87_cbz(16, true, exact_zero);
                dynasm!(self.code; .arch aarch64; fmov x16, d17; lsl x16, x16, 1);
                self.x87_cbnz(16, true, fallback);
            }
            X87Binary::Divide => {
                dynasm!(self.code; .arch aarch64; fmov x16, d16; lsl x16, x16, 1);
                self.x87_cbnz(16, true, fallback);
            }
            X87Binary::ReverseDivide => {
                dynasm!(self.code; .arch aarch64; fmov x16, d17; lsl x16, x16, 1);
                self.x87_cbnz(16, true, fallback);
            }
            X87Binary::Add => {
                dynasm!(self.code; .arch aarch64
                    ; fmov x16, d16
                    ; fmov x17, d17
                    ; eor x16, x16, x17
                    ; ror x16, x16, 63
                    ; cmp x16, 1
                );
                self.x87_b_cond(0, exact_zero);
                dynasm!(self.code; .arch aarch64
                    ; fmov x16, d16
                    ; orr x16, x16, x17
                    ; lsl x16, x16, 1
                );
                self.x87_cbnz(16, true, fallback);
            }
            X87Binary::Subtract | X87Binary::ReverseSubtract => {
                dynasm!(self.code; .arch aarch64
                    ; fmov x16, d16
                    ; fmov x17, d17
                    ; cmp x16, x17
                );
                self.x87_b_cond(0, exact_zero);
                dynasm!(self.code; .arch aarch64
                    ; orr x16, x16, x17
                    ; lsl x16, x16, 1
                );
                self.x87_cbnz(16, true, fallback);
            }
        }
    }
}
