//! x87 `FST`/`FSTP` 与 `FIST`/`FISTP`/`FISTTP` 内联 A64 整数快路径（共享 Arena 访存提交尾）。
use super::*;

impl Compiler {
    pub(super) fn x87_store(
        &mut self,
        instruction: &Instruction,
        destination: X87Destination,
        pop: bool,
    ) -> Result<(), CompileError> {
        let X87Destination::Memory { address, width } = destination else {
            let X87Destination::Stack(index) = destination else {
                unreachable!("only Stack and Memory variants exist");
            };
            self.x87_store_stack(instruction, index, pop);
            return Ok(());
        };
        let bytes = match width {
            X87Width::Single => 4,
            X87Width::Double => 8,
            X87Width::Extended => 10,
        };
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        self.known_flags = None;
        dynasm!(self.code; .arch aarch64; fmov d16, x16);
        let store_tail = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Store,
            23,
            x87::encode_store_memory(width, pop),
            store_tail,
            None,
        );
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        self.x87_slot_addr(17, 26);
        dynasm!(self.code; .arch aarch64
            ; ldp x23, x24, [x17]
            ; uxth w24, w24
        );
        match width {
            X87Width::Extended => {
                if pop {
                    self.x87_pop_status(25, 16, 17);
                }
            }
            X87Width::Single => self.x87_pack_narrow_fast(true, pop, fallback),
            X87Width::Double => self.x87_pack_narrow_fast(false, pop, fallback),
        }
        self.code.dynamic_label(store_tail);
        self.x87_emit_memory_store_tail(instruction, width, soft_mmu);
        Ok(())
    }

    fn x87_store_stack(&mut self, instruction: &Instruction, index: u8, pop: bool) {
        self.known_flags = None;
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Store,
            23,
            x87::encode_store_stack(index, pop),
            done,
            Some(next_pc),
        );
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x16, x25, 27, 3);
        self.x87_read_tag(24, 17, 25, 16);
        dynasm!(self.code; .arch aarch64; cmp x24, 3);
        self.x87_b_cond(0, fallback);
        // FSTP ST(0)（DD D8）仅需弹栈，零 Frame.x87 访存、单条存储提交。
        let idx = u32::from(index & 7);
        if idx == 0 && pop {
            dynasm!(self.code; .arch aarch64
                ; add x16, x16, 1
                ; bfi x25, x16, 27, 3
                ; mov x16, 3
                ; lsl x16, x16, x17
                ; orr x25, x25, x16
            );
            self.store64(25, Frame::X87_STATUS);
            self.checkpoint(next_pc, 0, false);
            self.code.dynamic_label(done);
            return;
        }
        // x24 = src_tag，x16 = TOP；目标物理槽写入 x26。
        if idx == 0 {
            dynasm!(self.code; .arch aarch64; mov x26, x16);
        } else {
            dynasm!(self.code; .arch aarch64
                ; add x26, x16, idx
                ; and x26, x26, 7
            );
        }
        self.x87_slot_addr(17, 16);
        dynasm!(self.code; .arch aarch64
            ; ldp x23, x16, [x17]
            ; uxth w16, w16
            ; fmov d17, x16
            ; add x17, x26, x26
            ; add x17, x17, 32
            ; mov x16, 3
            ; lsl x16, x16, x17
            ; bic x25, x25, x16
            ; lsl x16, x24, x17
            ; orr x25, x25, x16
            ; fmov x24, d17
        );
        if pop {
            self.x87_pop_status(25, 16, 17);
        }
        self.x87_commit_slot(instruction, 26, 23, 24, 25, 17);
        self.code.dynamic_label(done);
    }

    fn x87_pack_narrow_fast(&mut self, single: bool, pop: bool, fallback: DynamicLabel) {
        let normal = self.code.new_dynamic_label();
        let inexact = self.code.new_dynamic_label();
        let apply_pop = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w24, 0x7fff);
        self.x87_cbnz(16, false, normal);
        self.x87_cbnz(23, true, fallback); // 80 位非规格化 => 下溢回退
        if single {
            dynasm!(self.code; .arch aarch64; lsl w23, w24, 16);
        } else {
            dynasm!(self.code; .arch aarch64; lsl x23, x24, 48);
        }
        dynasm!(self.code; .arch aarch64; b =>apply_pop; =>normal);
        if single {
            self.x87_pack_f32_normal(fallback, inexact, apply_pop);
        } else {
            self.x87_pack_f64_normal(fallback, inexact, apply_pop);
        }
        self.code.dynamic_label(apply_pop);
        if pop {
            self.x87_pop_status(25, 16, 17);
        }
    }

    fn x87_pack_f32_normal(
        &mut self,
        fallback: DynamicLabel,
        inexact: DynamicLabel,
        apply_pop: DynamicLabel,
    ) {
        self.x87_tbz(23, 63, fallback);
        dynasm!(self.code; .arch aarch64
            ; sub w16, w16, 3, lsl 12
            ; sub w16, w16, 0xf80
            ; sub w17, w16, 1
            ; cmp w17, 254
        );
        self.x87_b_cond(2, fallback); // B.HS => 溢出 / 非规格化 / Inf / NaN
        dynasm!(self.code; .arch aarch64; ubfx x17, x23, 0, 40);
        self.x87_cbnz(17, true, inexact);
        dynasm!(self.code; .arch aarch64
            ; lsr x23, x23, 40
            ; and w23, w23, 0x007f_ffff
            ; orr w23, w23, w16, lsl 23
            ; and w17, w24, 0x8000
            ; orr w23, w23, w17, lsl 16
            ; b =>apply_pop
            ; =>inexact
        );
        self.x87_tbz(25, 5, fallback); // PE 未屏蔽
        dynasm!(self.code; .arch aarch64; tst w25, 0x0c00);
        self.x87_b_cond(1, fallback); // RC != 0（RN-even）
        dynasm!(self.code; .arch aarch64
            ; lsr x23, x23, 40
            ; orr x26, xzr, 0x0000_007f_ffff_ffff
            ; add x17, x17, x26
            ; and x26, x23, 1
            ; add x17, x17, x26
            ; add x23, x23, x17, lsr 40
            ; sub w16, w16, 1
            ; add w23, w23, w16, lsl 23
            ; lsr w17, w23, 23
            ; cmp w17, 255
        );
        self.x87_b_cond(2, fallback); // B.HS => 舍入进位溢出到 Inf
        dynasm!(self.code; .arch aarch64
            ; and w17, w24, 0x8000
            ; orr w23, w23, w17, lsl 16
            ; orr x25, x25, 0x20_0000
        );
    }

    fn x87_pack_f64_normal(
        &mut self,
        fallback: DynamicLabel,
        inexact: DynamicLabel,
        apply_pop: DynamicLabel,
    ) {
        self.x87_tbz(23, 63, fallback);
        dynasm!(self.code; .arch aarch64
            ; sub w16, w16, 3, lsl 12
            ; sub w16, w16, 0xc00
            ; sub w17, w16, 1
            ; cmp w17, 2046
        );
        self.x87_b_cond(2, fallback);
        dynasm!(self.code; .arch aarch64; and x17, x23, 0x7ff);
        self.x87_cbnz(17, true, inexact);
        dynasm!(self.code; .arch aarch64
            ; lsr x23, x23, 11
            ; and x23, x23, 0x000f_ffff_ffff_ffff
            ; orr x23, x23, x16, lsl 52
            ; and x17, x24, 0x8000
            ; orr x23, x23, x17, lsl 48
            ; b =>apply_pop
            ; =>inexact
        );
        self.x87_tbz(25, 5, fallback);
        dynasm!(self.code; .arch aarch64; tst w25, 0x0c00);
        self.x87_b_cond(1, fallback);
        dynasm!(self.code; .arch aarch64
            ; lsr x23, x23, 11
            ; add x17, x17, 0x3ff
            ; and x26, x23, 1
            ; add x17, x17, x26
            ; add x23, x23, x17, lsr 11
            ; sub x16, x16, 1
            ; add x23, x23, x16, lsl 52
            ; lsr x17, x23, 52
            ; cmp x17, 2047
        );
        self.x87_b_cond(2, fallback);
        dynasm!(self.code; .arch aarch64
            ; and x17, x24, 0x8000
            ; orr x23, x23, x17, lsl 48
            ; orr x25, x25, 0x20_0000
        );
    }

    fn x87_emit_memory_store_tail(
        &mut self,
        instruction: &Instruction,
        width: X87Width,
        soft_mmu: bool,
    ) {
        dynasm!(self.code; .arch aarch64; fmov x16, d16);
        if soft_mmu {
            match width {
                X87Width::Single => self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Word,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                ),
                X87Width::Double => self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Double,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                ),
                X87Width::Extended => self.x87_soft_mmu_ext_transfer(instruction, false),
            }
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            match width {
                X87Width::Single => self.emit_x64_store(instruction.pc, Width::Word, 23, 16),
                X87Width::Double => self.emit_x64_store(instruction.pc, Width::Double, 23, 16),
                X87Width::Extended => {
                    self.emit_x64_store(instruction.pc, Width::Double, 23, 16);
                    self.emit_x64_store_offset(instruction.pc, Width::Half, 24, 16, 8, 17);
                }
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }

    pub(super) fn x87_store_integer(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        pop: bool,
        truncate: bool,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Half | Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x87 integer store width"));
        }
        let bytes = width.bits() / 8;
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        self.known_flags = None;
        dynasm!(self.code; .arch aarch64; fmov d16, x16);
        let store_tail = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87StoreInteger,
            23,
            x87::encode_store_integer(width, truncate, pop),
            store_tail,
            None,
        );
        self.x87_pack_integer_fast(width.bits(), pop, truncate, fallback);
        self.code.dynamic_label(store_tail);
        dynasm!(self.code; .arch aarch64; fmov x16, d16);
        if soft_mmu {
            self.x64_soft_mmu_store_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            self.emit_store(width, 23, 16);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x87_pack_integer_fast(
        &mut self,
        bits: u8,
        pop: bool,
        truncate: bool,
        fallback: DynamicLabel,
    ) {
        let nonzero = self.code.new_dynamic_label();
        let lt_one = self.code.new_dynamic_label();
        let apply_sign = self.code.new_dynamic_label();
        let apply_pop = self.code.new_dynamic_label();
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        self.x87_slot_addr(17, 26);
        dynasm!(self.code; .arch aarch64
            ; ldp x23, x24, [x17]
            ; uxth w24, w24
            ; and w16, w24, 0x7fff
        );
        self.x87_cbnz(16, false, nonzero);
        self.x87_cbnz(23, true, fallback);
        dynasm!(self.code; .arch aarch64; mov x23, xzr; b =>apply_pop; =>nonzero);
        if !truncate {
            // 仅内联 RC=0（RN-even）与 RC=3（RZ chop / MSVC _ftol2），RC=1/2 回退。
            dynasm!(self.code; .arch aarch64
                ; ubfx w26, w25, 10, 2
                ; sub w17, w26, 1
                ; cmp w17, 2
            );
            self.x87_b_cond(3, fallback); // B.LO => RC in {1, 2}
        }
        dynasm!(self.code; .arch aarch64
            ; sub w16, w16, 3, lsl 12
            ; sub w16, w16, 0xfff
        );
        self.x87_tbnz(16, 31, lt_one); // exp < 0 => 0 < |x| < 1
        dynasm!(self.code; .arch aarch64; cmp w16, u32::from(bits - 2));
        self.x87_b_cond(8, fallback); // B.HI => exp >= bits - 1（含 INT_MIN / 溢出 / Inf / NaN）
        dynasm!(self.code; .arch aarch64
            ; mov w17, 63
            ; sub w17, w17, w16
            ; lsr x16, x23, x17
            ; neg x17, x17
            ; lsl x17, x23, x17
        );
        self.x87_cbz(17, true, apply_sign);
        self.x87_tbz(25, 5, fallback); // PE 未屏蔽
        let set_pe = self.code.new_dynamic_label();
        if !truncate {
            self.x87_cbnz(26, false, set_pe); // RC == 3 无需进位
            dynasm!(self.code; .arch aarch64
                ; orr x23, xzr, 0x8000_0000_0000_0000
                ; cmp x17, x23
                ; cset x23, hi
                ; and x17, x16, 1
                ; csel x23, x17, x23, eq
                ; add x16, x16, x23
            );
            self.x87_tbnz(24, 15, set_pe); // 负数允许舍入到 2^(bits-1) = INT_MIN
            self.x87_tbnz(16, bits - 1, fallback); // 正数舍入溢出
        }
        dynasm!(self.code; .arch aarch64
            ; =>set_pe
            ; orr x25, x25, 0x20_0000
            ; =>apply_sign
            ; tst w24, 0x8000
            ; cneg x23, x16, ne
            ; b =>apply_pop
            ; =>lt_one
        );
        self.x87_pack_integer_lt_one(truncate, fallback, apply_pop);
        self.code.dynamic_label(apply_pop);
        if pop {
            self.x87_pop_status(25, 16, 17);
        }
    }

    fn x87_pack_integer_lt_one(
        &mut self,
        truncate: bool,
        fallback: DynamicLabel,
        apply_pop: DynamicLabel,
    ) {
        self.x87_tbz(25, 5, fallback);
        if truncate {
            dynasm!(self.code; .arch aarch64
                ; mov x23, xzr
                ; orr x25, x25, 0x20_0000
            );
            return;
        }
        let lt_zero = self.code.new_dynamic_label();
        self.x87_cbnz(26, false, lt_zero); // RC == 3 -> 0
        dynasm!(self.code; .arch aarch64; cmn w16, 1);
        self.x87_b_cond(1, lt_zero); // exp != -1 -> 0
        dynasm!(self.code; .arch aarch64
            ; orr x17, xzr, 0x8000_0000_0000_0000
            ; cmp x23, x17
        );
        self.x87_b_cond(9, lt_zero); // B.LS => sig <= 0.5 -> 0（RN-even）
        dynasm!(self.code; .arch aarch64
            ; mov x16, 1
            ; tst w24, 0x8000
            ; cneg x23, x16, ne
            ; orr x25, x25, 0x20_0000
            ; b =>apply_pop
            ; =>lt_zero
            ; mov x23, xzr
            ; orr x25, x25, 0x20_0000
        );
    }
}
