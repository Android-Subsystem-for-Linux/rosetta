//! FISTP/FISTTP 的 80 位整数转换与内存提交。
use super::*;

impl Compiler {
    pub(super) fn x87_store_integer(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        pop: bool,
        truncate: bool,
    ) -> Result<(), CompileError> {
        if !pop {
            return Err(CompileError::Unsupported("x87 integer store mode"));
        }
        let bytes = width.bits() / 8;
        if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; fmov d16, x16);
        self.x87_read_stack(0);
        self.x87_convert_integer(width, truncate);
        self.x87_apply_exceptions(instruction);
        dynasm!(self.code; .arch aarch64; fmov d17, x17; fmov x16, d16);
        self.x64_write_probe(instruction, bytes, false);
        dynasm!(self.code; .arch aarch64; fmov x16, d16; fmov x17, d17; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; strh w17, [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w17, [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x17, [x16]),
            _ => return Err(CompileError::Unsupported("x87 integer store width")),
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.x87_pop(instruction);
        Ok(())
    }

    fn x87_convert_integer(&mut self, width: Width, truncate: bool) {
        let invalid = self.code.new_dynamic_label();
        let fraction = self.code.new_dynamic_label();
        let negative = self.code.new_dynamic_label();
        let valid = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let finished = self.code.new_dynamic_label();
        let nonzero = self.code.new_dynamic_label();
        if !truncate {
            self.load64(23, Frame::X87_STATUS);
            dynasm!(self.code; .arch aarch64;
                ubfx x25, x23, 10, 2;
                lsl x25, x25, 16;
                orr x24, x24, x25
            );
        }
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            lsr x26, x18, 15;
            and x23, x18, 0x7fff;
            cmp x23, x25;
            b.eq =>invalid;
            cbnz x23, =>nonzero;
            cbz x17, =>valid;
            mov x23, 1;
            =>nonzero
        );
        self.constant(25, 16383);
        dynasm!(self.code; .arch aarch64;
            sub x23, x23, x25;
            cmp x23, 63;
            b.gt =>invalid;
            mov x16, x17;
            cmp x23, 0;
            b.lt =>fraction
        );
        self.x87_integer_whole(truncate, valid, invalid);
        self.code.dynamic_label(fraction);
        self.x87_integer_fraction(truncate, valid);
        self.code.dynamic_label(valid);
        dynasm!(self.code; .arch aarch64; cbnz x26, =>negative);
        self.constant(
            23,
            match width {
                Width::Half => 0x7fff,
                Width::Word => 0x7fff_ffff,
                Width::Double => 0x7fff_ffff_ffff_ffff,
                _ => unreachable!("validated x87 integer width"),
            },
        );
        dynasm!(self.code; .arch aarch64; b =>done; =>negative);
        self.constant(
            23,
            match width {
                Width::Half => 0x8000,
                Width::Word => 0x8000_0000,
                Width::Double => 0x8000_0000_0000_0000,
                _ => unreachable!("validated x87 integer width"),
            },
        );
        self.code.dynamic_label(done);
        dynasm!(self.code; .arch aarch64; cmp x17, x23; b.hi =>invalid; cbz x26, =>finished);
        if width == Width::Double {
            dynasm!(self.code; .arch aarch64; neg x17, x17);
        } else {
            dynasm!(self.code; .arch aarch64; neg w17, w17);
        }
        dynasm!(self.code; .arch aarch64; b =>finished; =>invalid);
        self.constant(25, 0x20);
        dynasm!(self.code; .arch aarch64; bic x24, x24, x25; orr x24, x24, 1);
        self.constant(17, 1_u64 << (width.bits() - 1));
        self.code.dynamic_label(finished);
    }

    fn x87_integer_whole(&mut self, truncate: bool, valid: DynamicLabel, invalid: DynamicLabel) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let increment = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            mov x25, 63;
            sub x25, x25, x23;
            lsr x17, x17, x25;
            cmp x23, 63;
            b.eq =>valid;
            mov x23, 1;
            lsl x23, x23, x25;
            sub x23, x23, 1;
            and x16, x16, x23;
            cmp x16, 0;
            cset x23, ne;
            lsl x23, x23, 5;
            orr x24, x24, x23
        );
        if truncate {
            dynasm!(self.code; .arch aarch64; b =>valid);
            return;
        }
        dynasm!(self.code; .arch aarch64;
            ubfx x23, x24, 16, 2;
            cbz x23, =>nearest;
            cmp x23, 1;
            b.eq =>down;
            cmp x23, 2;
            b.eq =>up;
            b =>valid;
            =>nearest;
            mov x23, 1;
            lsl x23, x23, x25;
            lsr x23, x23, 1;
            cmp x16, x23;
            b.hi =>increment;
            b.ne =>valid;
            tst x17, 1;
            b.eq =>valid;
            b =>increment;
            =>down;
            cmp x26, 0;
            b.eq =>valid;
            cmp x16, 0;
            b.eq =>valid;
            b =>increment;
            =>up;
            cmp x26, 0;
            b.ne =>valid;
            cmp x16, 0;
            b.eq =>valid;
            =>increment;
            add x17, x17, 1;
            cbz x17, =>invalid;
            b =>valid
        );
    }

    fn x87_integer_fraction(&mut self, truncate: bool, valid: DynamicLabel) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let increment = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x17, xzr);
        self.constant(25, 0x20);
        dynasm!(self.code; .arch aarch64; orr x24, x24, x25);
        if truncate {
            dynasm!(self.code; .arch aarch64; b =>valid);
            return;
        }
        dynasm!(self.code; .arch aarch64;
            mov x25, x23;
            ubfx x23, x24, 16, 2;
            cbz x23, =>nearest;
            cmp x23, 1;
            b.eq =>down;
            cmp x23, 2;
            b.eq =>up;
            b =>valid;
            =>nearest;
            cmn x25, 1;
            b.ne =>valid
        );
        self.constant(23, 1 << 63);
        dynasm!(self.code; .arch aarch64;
            cmp x16, x23;
            b.hi =>increment;
            b =>valid;
            =>down;
            cmp x26, 0;
            b.eq =>valid;
            b =>increment;
            =>up;
            cmp x26, 0;
            b.ne =>valid;
            =>increment;
            mov x17, 1;
            b =>valid
        );
    }
}
