//! FXSAVE/FXRSTOR的512字节映像、完整FP状态和逐段提交点。
mod environment;

use super::*;

const IMAGE_BYTES: u16 = 512;
const MXCSR_MASK: u64 = 0xffbf;

impl Compiler {
    pub(in crate::backend) fn x64_fx_state(
        &mut self,
        instruction: &Instruction,
        restore: bool,
        wide: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        if !self.x64_memory_address_wide(instruction, address, IMAGE_BYTES)? {
            return Ok(());
        }
        self.x64_alignment(instruction, 16);
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        let wide = wide && self.isa == Isa::X64;
        if restore {
            self.fx_restore(instruction, wide);
        } else {
            self.fx_save(instruction, wide);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn fx_save(&mut self, instruction: &Instruction, wide: bool) {
        self.fx_save_x87(instruction, wide);
        self.fx_save_sse(instruction);
    }

    pub(in crate::backend) fn fx_save_x87(&mut self, instruction: &Instruction, wide: bool) {
        self.load64(16, Frame::X87_STATUS);
        self.fx_store(instruction, 0, 4);
        dynasm!(self.code; .arch aarch64; lsr x16, x16, 48);
        self.fx_store(instruction, 6, 2);
        self.load64(16, Frame::X87_STATUS);
        self.fx_compress_tag();
        self.fx_store(instruction, 4, 1);
        self.fx_save_pointer(instruction, wide, Frame::X87_IP, 8);
        self.fx_save_pointer(instruction, wide, Frame::X87_DP, 16);
        for index in 0..8u32 {
            self.fx_x87_slot_address(index);
            dynasm!(self.code; .arch aarch64;
                ldr x16, [x17];
                ldrh w26, [x17, 8]
            );
            self.fx_store(instruction, 32 + index * 16, 8);
            dynasm!(self.code; .arch aarch64; mov x16, x26);
            self.fx_store(instruction, 40 + index * 16, 2);
        }
    }

    pub(in crate::backend) fn fx_save_sse(&mut self, instruction: &Instruction) {
        self.load64(16, Frame::MXCSR);
        self.fx_store(instruction, 24, 4);
        self.constant(16, MXCSR_MASK);
        self.fx_store(instruction, 28, 4);
        let count = if self.isa == Isa::X86 { 8u32 } else { 16u32 };
        for index in 0..count {
            self.code
                .push_u32(0x4ea0_1c00 | (index << 16) | (index << 5) | 16);
            self.fx_store_vector(instruction, 160 + index * 16);
        }
    }

    fn fx_save_pointer(&mut self, instruction: &Instruction, wide: bool, source: u32, offset: u32) {
        self.load64(16, source);
        self.fx_store(instruction, offset, if wide { 8 } else { 4 });
        if !wide {
            self.load64(16, Frame::X87_SELECTORS);
            if offset == 16 {
                dynasm!(self.code; .arch aarch64; lsr x16, x16, 16);
            }
            self.fx_store(instruction, offset + 4, 2);
        }
    }

    pub(in crate::backend) fn fx_restore(&mut self, instruction: &Instruction, wide: bool) {
        self.fx_restore_sse(instruction);
        self.fx_restore_x87(instruction, wide);
    }

    pub(in crate::backend) fn fx_restore_x87(&mut self, instruction: &Instruction, wide: bool) {
        self.fx_restore_status(instruction);
        self.fx_restore_pointer(instruction, wide, Frame::X87_IP, 8);
        self.fx_restore_pointer(instruction, wide, Frame::X87_DP, 16);
        for index in 0..8u32 {
            self.fx_read_vector(instruction, 32 + index * 16, 16);
            self.fx_x87_slot_address(index);
            dynasm!(self.code; .arch aarch64; str q16, [x17]);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
    }

    /// 计算逻辑 `ST(logical)` 对应物理槽 `Frame.x87[(TOP + logical) & 7]` 的宿主地址存入 `x17`。
    pub(super) fn fx_x87_slot_address(&mut self, logical: u32) {
        self.load64(17, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x17, x17, 27, 3;
            add x17, x17, logical;
            and x17, x17, 7;
            lsl x17, x17, 4;
            add x17, x17, Frame::X87;
            add x17, x28, x17
        );
    }

    pub(in crate::backend) fn fx_restore_sse(&mut self, instruction: &Instruction) {
        self.fx_restore_mxcsr(instruction);
        let count = if self.isa == Isa::X86 { 8u32 } else { 16u32 };
        for index in 0..count {
            self.fx_read_vector(instruction, 160 + index * 16, index as u8);
        }
    }

    fn fx_restore_mxcsr(&mut self, instruction: &Instruction) {
        self.fx_read(instruction, 24, 4);
        self.validate_mxcsr(instruction);
        self.store64(16, Frame::MXCSR);
        self.x64_mxcsr_apply();
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn validate_mxcsr(&mut self, instruction: &Instruction) {
        dynasm!(self.code; .arch aarch64; fmov d17, x16);
        self.constant(17, !MXCSR_MASK & 0xffff_ffff);
        dynasm!(self.code; .arch aarch64; and x16, x16, x17);
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.zero_condition(16, true, true, fault);
        dynasm!(self.code; .arch aarch64; fmov x16, d17);
    }

    fn fx_restore_status(&mut self, instruction: &Instruction) {
        self.fx_read(instruction, 0, 4);
        dynasm!(self.code; .arch aarch64; fmov d17, x16);
        self.fx_read(instruction, 6, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 48;
            fmov d17, x17
        );
        self.fx_read(instruction, 4, 1);
        self.fx_expand_tag();
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 32
        );
        self.store64(17, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn fx_restore_pointer(
        &mut self,
        instruction: &Instruction,
        wide: bool,
        destination: u32,
        offset: u32,
    ) {
        self.fx_read(instruction, offset, if wide { 8 } else { 4 });
        self.store64(16, destination);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if !wide {
            self.fx_read(instruction, offset + 4, 2);
            if offset == 8 {
                self.load64(17, Frame::X87_SELECTORS);
                dynasm!(self.code; .arch aarch64;
                    and x17, x17, 0xffff_ffff_ffff_0000;
                    orr x16, x16, x17
                );
            } else {
                dynasm!(self.code; .arch aarch64; lsl x16, x16, 16);
                self.load64(17, Frame::X87_SELECTORS);
                dynasm!(self.code; .arch aarch64;
                    and x17, x17, 0xffff;
                    orr x16, x16, x17
                );
            }
            self.store64(16, Frame::X87_SELECTORS);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
    }

    pub(in crate::backend) fn fx_read(
        &mut self,
        instruction: &Instruction,
        offset: u32,
        bytes: u8,
    ) {
        dynasm!(self.code; .arch aarch64; add x17, x23, offset);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match bytes {
            1 => dynasm!(self.code; .arch aarch64; ldrb w16, [x17]),
            2 => dynasm!(self.code; .arch aarch64; ldrh w16, [x17]),
            4 => dynasm!(self.code; .arch aarch64; ldr w16, [x17]),
            8 => dynasm!(self.code; .arch aarch64; ldr x16, [x17]),
            _ => unreachable!("FX scalar width"),
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    pub(in crate::backend) fn fx_read_vector(
        &mut self,
        instruction: &Instruction,
        offset: u32,
        destination: u8,
    ) {
        dynasm!(self.code; .arch aarch64; add x17, x23, offset);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32(0x3dc0_0000 | (17 << 5) | u32::from(destination));
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    pub(in crate::backend) fn fx_store(
        &mut self,
        instruction: &Instruction,
        offset: u32,
        bytes: u8,
    ) {
        dynasm!(self.code; .arch aarch64; add x17, x23, offset);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match bytes {
            1 => dynasm!(self.code; .arch aarch64; strb w16, [x17]),
            2 => dynasm!(self.code; .arch aarch64; strh w16, [x17]),
            4 => dynasm!(self.code; .arch aarch64; str w16, [x17]),
            8 => dynasm!(self.code; .arch aarch64; str x16, [x17]),
            _ => unreachable!("FX scalar width"),
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    pub(in crate::backend) fn fx_store_vector(&mut self, instruction: &Instruction, offset: u32) {
        dynasm!(self.code; .arch aarch64; add x17, x23, offset);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; str q16, [x17]);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn fx_compress_tag(&mut self) {
        dynasm!(self.code; .arch aarch64;
            ubfx x17, x16, 32, 16;
            and w16, w17, 0x55555555;
            lsr w17, w17, 1;
            and w17, w17, 0x55555555;
            and w16, w16, w17;
            mvn w16, w16;
            and w16, w16, 0x55555555;
            orr w16, w16, w16, lsr 1;
            and w16, w16, 0x33333333;
            orr w16, w16, w16, lsr 2;
            and w16, w16, 0x0f0f0f0f;
            orr w16, w16, w16, lsr 4;
            and w16, w16, 0xff
        );
    }

    fn fx_expand_tag(&mut self) {
        dynasm!(self.code; .arch aarch64;
            and w16, w16, 0xff;
            orr w16, w16, w16, lsl 4;
            and w16, w16, 0x0f0f0f0f;
            orr w16, w16, w16, lsl 2;
            and w16, w16, 0x33333333;
            orr w16, w16, w16, lsl 1;
            and w16, w16, 0x55555555;
            orr w16, w16, w16, lsl 1;
            mvn w16, w16;
            and w16, w16, 0xffff
        );
    }
}
