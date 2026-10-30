//! FLD 的常量、内存格式转换与压栈。
use super::*;

impl Compiler {
    pub(super) fn x87_load(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
    ) -> Result<(), CompileError> {
        match source {
            X87Source::Stack(index) => self.x87_read_stack(index),
            X87Source::Constant(constant) => self.x87_constant(constant),
            X87Source::Memory { address, width } => {
                self.x87_load_memory(instruction, address, width)?
            }
            X87Source::IntegerMemory { address, width } => {
                self.x87_load_integer_memory(instruction, address, width)?
            }
        }
        self.x87_push(instruction);
        Ok(())
    }

    fn x87_constant(&mut self, constant: X87Constant) {
        let (low, high, tag) = match constant {
            X87Constant::One => (0x8000_0000_0000_0000, 0x3fff, 0),
            X87Constant::Log2Ten => (0xd49a_784b_cd1b_8afe, 0x4000, 0),
            X87Constant::Log2E => (0xb8aa_3b29_5c17_f0bc, 0x3fff, 0),
            X87Constant::Pi => (0xc90f_daa2_2168_c235, 0x4000, 0),
            X87Constant::Log10Two => (0x9a20_9a84_fbcf_f798, 0x3ffd, 0),
            X87Constant::NaturalLogTwo => (0xb172_17f7_d1cf_79ac, 0x3ffe, 0),
            X87Constant::Zero => (0, 0, 1),
        };
        self.constant(17, low);
        self.constant(18, high);
        self.constant(24, 0);
        self.constant(26, tag);
    }

    pub(super) fn x87_load_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: X87Width,
    ) -> Result<(), CompileError> {
        let bytes = match width {
            X87Width::Single => 4,
            X87Width::Double => 8,
            X87Width::Extended => 10,
        };
        if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            X87Width::Single => {
                dynasm!(self.code; .arch aarch64; ldr w26, [x16]);
                self.x64_read_barrier();
                self.x87_convert_narrow(true);
            }
            X87Width::Double => {
                dynasm!(self.code; .arch aarch64; ldr x26, [x16]);
                self.x64_read_barrier();
                self.x87_convert_narrow(false);
            }
            X87Width::Extended => {
                dynasm!(self.code; .arch aarch64; ldr x17, [x16]; ldrh w18, [x16, 8]);
                self.x64_read_barrier();
                self.x87_extended_status();
            }
        }
        self.x87_tag_from_value();
        Ok(())
    }

    fn x87_convert_narrow(&mut self, single: bool) {
        let zero = self.code.new_dynamic_label();
        let subnormal = self.code.new_dynamic_label();
        let special = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x24, xzr);
        if single {
            dynasm!(self.code; .arch aarch64;
                lsr x18, x26, 31;
                lsl x18, x18, 15;
                ubfx x16, x26, 23, 8
            );
            self.constant(25, 0x007f_ffff);
        } else {
            dynasm!(self.code; .arch aarch64;
                lsr x18, x26, 63;
                lsl x18, x18, 15;
                ubfx x16, x26, 52, 11
            );
            self.constant(25, 0x000f_ffff_ffff_ffff);
        }
        dynasm!(self.code; .arch aarch64;
            and x17, x26, x25;
            cbz x16, =>zero;
            cmp x16, if single { 0xff } else { 0x7ff };
            b.eq =>special;
            b =>subnormal;
            =>zero;
            cbnz x17, =>subnormal;
            mov x17, xzr;
            b =>done;
            =>subnormal
        );
        self.x87_load_narrow_normal(single, done);
        self.code.dynamic_label(special);
        self.x87_load_narrow_special(single, done);
        self.code.dynamic_label(done);
    }

    fn x87_load_narrow_normal(&mut self, single: bool, done: DynamicLabel) {
        let subnormal = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cbz x16, =>subnormal);
        self.constant(
            25,
            if single {
                0x0080_0000
            } else {
                0x0010_0000_0000_0000
            },
        );
        dynasm!(self.code; .arch aarch64; orr x17, x17, x25);
        if single {
            self.constant(25, 16256);
            dynasm!(self.code; .arch aarch64; add x16, x16, x25; lsl x17, x17, 40);
        } else {
            self.constant(25, 15360);
            dynasm!(self.code; .arch aarch64; add x16, x16, x25; lsl x17, x17, 11);
        }
        dynasm!(self.code; .arch aarch64; orr x18, x18, x16; b =>done; =>subnormal);
        dynasm!(self.code; .arch aarch64; orr x24, x24, 2);
        if single {
            dynasm!(self.code; .arch aarch64;
                clz w16, w17;
                add x25, x16, 32;
                lsl x17, x17, x25;
                mov x25, 31;
                sub x25, x25, x16
            );
            self.constant(16, 16234);
        } else {
            dynasm!(self.code; .arch aarch64;
                clz x16, x17;
                lsl x17, x17, x16;
                mov x25, 63;
                sub x25, x25, x16
            );
            self.constant(16, 15309);
        }
        dynasm!(self.code; .arch aarch64; add x25, x25, x16; orr x18, x18, x25; b =>done);
    }

    fn x87_load_narrow_special(&mut self, single: bool, done: DynamicLabel) {
        self.constant(
            25,
            if single {
                0x0080_0000
            } else {
                0x0010_0000_0000_0000
            },
        );
        dynasm!(self.code; .arch aarch64; orr x17, x17, x25);
        if single {
            dynasm!(self.code; .arch aarch64; lsl x17, x17, 40);
        } else {
            dynasm!(self.code; .arch aarch64; lsl x17, x17, 11);
        }
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64; orr x18, x18, x25);
        self.constant(25, 0x3fff_ffff_ffff_ffff);
        dynasm!(self.code; .arch aarch64; and x16, x17, x25; cbz x16, =>done);
        self.constant(25, 1 << 62);
        dynasm!(self.code; .arch aarch64; and x16, x17, x25; cbnz x16, =>done);
        dynasm!(self.code; .arch aarch64; orr x24, x24, 1; orr x17, x17, x25);
    }

    fn x87_extended_status(&mut self) {
        let no_denormal = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x24, xzr; and x16, x18, 0x7fff; cbnz x16, =>no_denormal);
        dynasm!(self.code; .arch aarch64; cbz x17, =>no_denormal; orr x24, x24, 2; =>no_denormal);
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64; cmp x16, x25; b.ne =>done);
        self.constant(25, 1 << 62);
        dynasm!(self.code; .arch aarch64; and x16, x17, x25; cbnz x16, =>done);
        self.constant(25, 0x3fff_ffff_ffff_ffff);
        dynasm!(self.code; .arch aarch64; and x16, x17, x25; cbz x16, =>done);
        self.constant(25, 1 << 62);
        dynasm!(self.code; .arch aarch64; orr x24, x24, 1; orr x17, x17, x25; =>done);
    }

    pub(super) fn x87_load_integer_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
    ) -> Result<(), CompileError> {
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh w26, [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr w26, [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr x26, [x16]),
            _ => return Err(CompileError::Unsupported("x87 integer load width")),
        }
        self.x64_read_barrier();
        self.x87_integer_to_extended(width);
        Ok(())
    }

    fn x87_integer_to_extended(&mut self, width: Width) {
        let negative = self.code.new_dynamic_label();
        let convert = self.code.new_dynamic_label();
        let zero = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; sbfm x26, x26, 0, 15),
            Width::Word => dynasm!(self.code; .arch aarch64; sbfm x26, x26, 0, 31),
            Width::Double => {}
            _ => unreachable!("validated integer load width"),
        }
        dynasm!(self.code; .arch aarch64;
            cbz x26, =>zero;
            mov x25, x26;
            tbnz x26, 63, =>negative;
            mov x18, xzr;
            b =>convert;
            =>negative;
            neg x25, x25;
            mov x18, 0x8000;
            =>convert;
            clz x23, x25;
            mov x24, 63;
            sub x24, x24, x23;
            mov x23, 63;
            sub x23, x23, x24;
            lsl x17, x25, x23
        );
        self.constant(23, 16383);
        dynasm!(self.code; .arch aarch64;
            add x23, x23, x24;
            orr x18, x18, x23;
            mov x26, xzr;
            mov x24, xzr;
            b =>done;
            =>zero;
            mov x17, xzr;
            mov x18, xzr;
            mov x26, 1;
            mov x24, xzr;
            =>done
        );
    }
}
