//! FCOMI/FUCOMI/FUCOMPP 的 NaN 分类、全序比较与条件提交。
use super::*;

impl Compiler {
    pub(super) fn x87_compare(
        &mut self,
        instruction: &Instruction,
        other: u8,
        ordered: bool,
        result: X87CompareResult,
        pop: u8,
    ) -> Result<(), CompileError> {
        self.known_flags = None;
        self.x87_read_stack(0);
        dynasm!(self.code; .arch aarch64;
            fmov d16, x17;
            fmov d17, x18;
            fmov d20, x24
        );
        self.x87_read_stack(other);
        dynasm!(self.code; .arch aarch64;
            fmov d18, x17;
            fmov d19, x18;
            fmov x25, d20;
            orr x24, x24, x25
        );
        self.x87_compare_condition(ordered);
        dynasm!(self.code; .arch aarch64; fmov d21, x23);
        self.x87_apply_exceptions(instruction);
        match result {
            X87CompareResult::Rflags => self.x87_compare_rflags(),
            X87CompareResult::Status => self.x87_compare_status(),
        }
        for _ in 0..pop {
            self.x87_pop(instruction);
        }
        if pop == 0 {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn x87_compare_condition(&mut self, ordered: bool) {
        let unordered = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let no_ie = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; fmov d20, x24; fmov x17, d16; fmov x18, d17);
        self.x87_nan_kind();
        dynasm!(self.code; .arch aarch64;
            mov x16, x25;
            fmov x17, d18;
            fmov x18, d19
        );
        self.x87_nan_kind();
        dynasm!(self.code; .arch aarch64;
            orr x25, x25, x16;
            and x23, x25, 1;
            cbnz x23, =>unordered;
            fmov x17, d16;
            fmov x18, d17;
            fmov x25, d18;
            fmov x26, d19
        );
        self.x87_compare_finite();
        dynasm!(self.code; .arch aarch64; b =>done; =>unordered);
        if ordered {
            dynasm!(self.code; .arch aarch64; orr x24, x24, 1);
        } else {
            dynasm!(self.code; .arch aarch64; and x25, x25, 2; cbz x25, =>no_ie; orr x24, x24, 1; =>no_ie);
        }
        dynasm!(self.code; .arch aarch64; fmov d20, x24; mov x23, 3; =>done);
        dynasm!(self.code; .arch aarch64; fmov x24, d20);
    }

    fn x87_nan_kind(&mut self) {
        let done = self.code.new_dynamic_label();
        self.constant(26, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            mov x25, xzr;
            and x23, x18, 0x7fff;
            cmp x23, x26;
            b.ne =>done
        );
        self.constant(23, 0x7fff_ffff_ffff_ffff);
        dynasm!(self.code; .arch aarch64; and x23, x17, x23; cbz x23, =>done; mov x25, 1);
        self.constant(23, 1 << 62);
        dynasm!(self.code; .arch aarch64; and x23, x17, x23; cbnz x23, =>done; orr x25, x25, 2; =>done);
    }

    fn x87_compare_finite(&mut self) {
        let not_zero = self.code.new_dynamic_label();
        let different = self.code.new_dynamic_label();
        let greater = self.code.new_dynamic_label();
        let less = self.code.new_dynamic_label();
        let equal = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let magnitude_high = self.code.new_dynamic_label();
        let magnitude_low = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            and x23, x18, 0x7fff;
            and x24, x26, 0x7fff;
            cbnz x23, =>not_zero;
            cbnz x17, =>not_zero;
            cbnz x24, =>not_zero;
            cbnz x25, =>not_zero;
            mov x23, 2;
            b =>done;
            =>not_zero;
            and x23, x18, 0x8000;
            and x24, x26, 0x8000;
            cmp x23, x24;
            b.ne =>different;
            and x23, x18, 0x7fff;
            and x24, x26, 0x7fff;
            cmp x23, x24;
            b.hi =>magnitude_high;
            b.lo =>magnitude_low;
            cmp x17, x25;
            b.hi =>magnitude_high;
            b.lo =>magnitude_low;
            b =>equal;
            =>different;
            and x23, x18, 0x8000;
            cbz x23, =>greater;
            b =>less;
            =>magnitude_high;
            and x23, x18, 0x8000;
            cbz x23, =>greater;
            b =>less;
            =>magnitude_low;
            and x23, x18, 0x8000;
            cbz x23, =>less;
            b =>greater;
            =>greater;
            mov x23, 0;
            b =>done;
            =>less;
            mov x23, 1;
            b =>done;
            =>equal;
            mov x23, 2;
            =>done
        );
    }

    fn x87_compare_rflags(&mut self) {
        let less = self.code.new_dynamic_label();
        let equal = self.code.new_dynamic_label();
        let unordered = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; fmov x25, d21);
        self.load64(23, Frame::FLAGS);
        self.constant(24, 0x45);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x24;
            cmp x25, 1;
            b.eq =>less;
            cmp x25, 2;
            b.eq =>equal;
            cmp x25, 3;
            b.eq =>unordered;
            mov x24, xzr;
            b =>done;
            =>less;
            mov x24, 1;
            b =>done;
            =>equal;
            mov x24, 0x40;
            b =>done;
            =>unordered;
            mov x24, 0x45;
            =>done;
            orr x23, x23, x24
        );
        self.store64(23, Frame::FLAGS);
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp xzr, xzr, [x28, deferred];
            stp xzr, xzr, [x28, deferred + 16];
            mov x19, xzr;
            mov x20, xzr;
            mov x21, xzr;
            mov x22, xzr
        );
    }

    fn x87_compare_status(&mut self) {
        let less = self.code.new_dynamic_label();
        let equal = self.code.new_dynamic_label();
        let unordered = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; fmov x25, d21);
        self.load64(23, Frame::X87_STATUS);
        self.constant(24, 0x4500_0000);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x24;
            cmp x25, 1;
            b.eq =>less;
            cmp x25, 2;
            b.eq =>equal;
            cmp x25, 3;
            b.eq =>unordered;
            mov x24, xzr;
            b =>done;
            =>less;
            mov x24, 1 << 24;
            b =>done;
            =>equal;
            mov x24, 1 << 30;
            b =>done;
            =>unordered;
            mov x24, 0x4500_0000;
            =>done;
            orr x23, x23, x24
        );
        self.store64(23, Frame::X87_STATUS);
    }
}
