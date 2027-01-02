//! x87 比较（`FCOM`/`FCOMP`/`FCOMPP`/`FUCOM*`/`FTST`/`FCOMI*`/`FUCOMI*`）内联 A64 整数快路径。
use super::*;

impl Compiler {
    pub(super) fn x87_compare(
        &mut self,
        instruction: &Instruction,
        other: X87Source,
        ordered: bool,
        result: X87CompareResult,
        pop: u8,
    ) -> Result<(), CompileError> {
        let Some(source_code) = self.x87_capture_source(instruction, other)? else {
            return Ok(());
        };
        self.known_flags = None;
        let rflags = result == X87CompareResult::Rflags;
        let packed = x87::encode_compare(source_code, ordered, rflags, pop);
        if !matches!(
            other,
            X87Source::Stack(_)
                | X87Source::Constant(X87Constant::Zero)
                | X87Source::Memory {
                    width: X87Width::Single | X87Width::Double,
                    ..
                }
        ) {
            self.constant(25, packed);
            self.emit_x87_helper_call(instruction, HelperId::X87Compare);
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            return Ok(());
        }
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Compare,
            25,
            packed,
            done,
            Some(next_pc),
        );
        if rflags {
            // 有未物化延迟标志时交冷路径精确物化并保留 SF/OF/AF。
            self.x87_cbnz(22, true, fallback);
        }
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        self.x87_slot_addr(17, 26);
        dynasm!(self.code; .arch aarch64
            ; ldp x16, x17, [x17]
            ; uxth w17, w17
            ; and w24, w17, 0x7fff
            ; add w24, w24, 1
        );
        self.x87_tbnz(24, 15, fallback); // ST(0) 为 Inf / NaN（x23 未破坏）
        dynasm!(self.code; .arch aarch64
            ; fmov d16, x16
            ; fmov d17, x17
        );
        self.x87_compare_decode_right(other, fallback);
        self.x87_compare_finite_and_commit(rflags, pop, next_pc);
        self.code.dynamic_label(done);
        Ok(())
    }

    fn x87_compare_decode_right(&mut self, other: X87Source, fallback: DynamicLabel) {
        match other {
            X87Source::Stack(index) => {
                let idx = u32::from(index & 7);
                if idx == 0 {
                    dynasm!(self.code; .arch aarch64; mov x24, x26);
                } else {
                    dynasm!(self.code; .arch aarch64
                        ; add x24, x26, idx
                        ; and x24, x24, 7
                    );
                }
                self.x87_read_tag(16, 17, 25, 24);
                dynasm!(self.code; .arch aarch64; cmp x16, 3);
                self.x87_b_cond(0, fallback);
                self.x87_slot_addr(17, 24);
                dynasm!(self.code; .arch aarch64
                    ; ldp x16, x17, [x17]
                    ; uxth w17, w17
                    ; and w24, w17, 0x7fff
                    ; add w24, w24, 1
                );
                self.x87_tbnz(24, 15, fallback);
            }
            X87Source::Constant(X87Constant::Zero) => {
                dynasm!(self.code; .arch aarch64
                    ; mov x16, xzr
                    ; mov w17, wzr
                );
            }
            X87Source::Memory {
                width: X87Width::Single,
                ..
            } => self.x87_compare_decode_f32(fallback),
            X87Source::Memory {
                width: X87Width::Double,
                ..
            } => self.x87_compare_decode_f64(fallback),
            _ => unreachable!("filtered before inline compare"),
        }
    }

    fn x87_compare_decode_f32(&mut self, fallback: DynamicLabel) {
        let special = self.code.new_dynamic_label();
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64
            ; ubfx w16, w23, 23, 8
            ; sub w17, w16, 1
            ; cmp w17, 254
        );
        self.x87_b_cond(2, special);
        dynasm!(self.code; .arch aarch64
            ; lsr w17, w23, 31
            ; lsl w17, w17, 15
            ; add w16, w16, 3, lsl 12
            ; add w16, w16, 0xf80
            ; orr w17, w17, w16
            ; lsl x16, x23, 40
            ; orr x16, x16, 0x8000_0000_0000_0000
            ; b =>ready
            ; =>special
            ; tst w23, 0x7fff_ffff
        );
        self.x87_b_cond(1, fallback);
        dynasm!(self.code; .arch aarch64
            ; lsr w17, w23, 16
            ; mov x16, xzr
            ; =>ready
        );
    }

    fn x87_compare_decode_f64(&mut self, fallback: DynamicLabel) {
        let special = self.code.new_dynamic_label();
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64
            ; ubfx x16, x23, 52, 11
            ; sub x17, x16, 1
            ; cmp x17, 2046
        );
        self.x87_b_cond(2, special);
        dynasm!(self.code; .arch aarch64
            ; lsr x17, x23, 63
            ; lsl x17, x17, 15
            ; add x16, x16, 3, lsl 12
            ; add x16, x16, 0xc00
            ; orr x17, x17, x16
            ; lsl x16, x23, 11
            ; orr x16, x16, 0x8000_0000_0000_0000
            ; b =>ready
            ; =>special
            ; lsl x17, x23, 1
        );
        self.x87_cbnz(17, true, fallback);
        dynasm!(self.code; .arch aarch64
            ; lsr x17, x23, 48
            ; mov x16, xzr
            ; =>ready
        );
    }

    fn x87_compare_finite_and_commit(&mut self, rflags: bool, pop: u8, next_pc: Pc) {
        let same_sign = self.code.new_dynamic_label();
        let diff_mag = self.code.new_dynamic_label();
        let have_cond = self.code.new_dynamic_label();
        // 还原 left=(x23, w24)，规范化 -0.0 -> +0.0，比较得 cond in {0:>, 1:<, 2:==} 于 w26。
        dynasm!(self.code; .arch aarch64
            ; fmov x23, d16
            ; fmov x24, d17
            ; and w26, w24, 0x7fff
            ; orr x26, x26, x23
            ; cmp x26, 0
            ; csel w24, wzr, w24, eq
            ; and w26, w17, 0x7fff
            ; orr x26, x26, x16
            ; cmp x26, 0
            ; csel w17, wzr, w17, eq
            ; eor w26, w24, w17
            ; tbz w26, 15, =>same_sign
            ; lsr w26, w24, 15
            ; b =>have_cond
            ; =>same_sign
            ; cmp w24, w17
            ; b.ne =>diff_mag
            ; cmp x23, x16
            ; b.ne =>diff_mag
            ; mov w26, 2
            ; b =>have_cond
            ; =>diff_mag
            ; cset w26, lo
            ; eor w26, w26, w24, lsr 15
            ; =>have_cond
        );
        if rflags {
            self.x87_compare_commit_rflags(pop, next_pc);
            return;
        }
        self.constant(17, 0x4700_0000);
        dynasm!(self.code; .arch aarch64
            ; bic x25, x25, x17
            ; cmp w26, 1
            ; mov x16, xzr
            ; mov x17, 0x0100_0000
            ; csel x16, x17, x16, eq
            ; mov x17, 0x4000_0000
            ; csel x16, x17, x16, hi
            ; orr x25, x25, x16
        );
        for _ in 0..pop {
            self.x87_pop_status(25, 16, 17);
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(next_pc, 0, false);
    }

    fn x87_compare_commit_rflags(&mut self, pop: u8, next_pc: Pc) {
        self.load64(24, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64
            ; cmp w26, 1
            ; mov w16, wzr
            ; mov w17, 1
            ; csel w16, w17, w16, eq
            ; mov w17, 0x40
            ; csel w16, w17, w16, hi
            ; mov w17, 0x45
            ; bic x24, x24, x17
            ; orr x24, x24, x16
        );
        for _ in 0..pop {
            self.x87_pop_status(25, 16, 17);
        }
        let commit_layout = self.layout(Layout {
            preserve_deferred: true,
            complete_x87: Some(Box::new(X87Completion::FlagsAndStatus {
                flags_reg: 24,
                status_reg: (pop > 0).then_some(25),
            })),
            ..Layout::default()
        });
        self.checkpoint(next_pc, commit_layout, false);
        self.store64(24, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64
            ; mov x19, xzr
            ; mov x20, xzr
            ; mov x21, xzr
            ; mov x22, xzr
        );
        self.x64_deferred_dirty = true;
        if pop > 0 {
            self.store64(25, Frame::X87_STATUS);
        }
        self.checkpoint(next_pc, 0, false);
    }
}
