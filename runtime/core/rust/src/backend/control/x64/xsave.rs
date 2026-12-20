//! 标准 XSAVE/XRSTOR 的 XCR0 掩码、头部验证与分段恢复。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;

const IMAGE_BYTES: u16 = 832;
const SUPPORTED_XCR0: u64 = 7;

impl Compiler {
    pub(in crate::backend) fn x64_xstate(
        &mut self,
        instruction: &Instruction,
        restore: bool,
        wide: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        self.xsave_mask(instruction)?;
        if !self.x64_memory_address_wide(instruction, address, IMAGE_BYTES)? {
            return Ok(());
        }
        self.x64_alignment(instruction, 64);
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if restore {
            self.xsave_validate_image(instruction);
            self.xsave_restore_features(instruction, wide);
        } else {
            self.xsave_features(instruction, wide);
            self.xsave_header(instruction);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_xgetbv(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let register = self.read(Value::Register(Register::Gpr(1)), 16)?;
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.zero_condition(register, true, true, fault);
        self.constant(16, SUPPORTED_XCR0);
        self.write(Register::Gpr(0), 16, Width::Double)?;
        self.write(Register::Gpr(2), 31, Width::Double)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn xsave_mask(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        let low = self.read(Value::Register(Register::Gpr(0)), 24)?;
        if low != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(low));
        }
        let high = self.read(Value::Register(Register::Gpr(2)), 25)?;
        if high != 25 {
            dynasm!(self.code; .arch aarch64; mov x25, X(high));
        }
        dynasm!(self.code; .arch aarch64; lsl x25, x25, 32; orr x24, x24, x25);
        self.constant(25, !SUPPORTED_XCR0);
        dynasm!(self.code; .arch aarch64; and x25, x24, x25);
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.zero_condition(25, true, true, fault);
        Ok(())
    }

    fn xsave_features(&mut self, instruction: &Instruction, wide: bool) {
        let no_x87 = self.code.new_dynamic_label();
        let no_sse = self.code.new_dynamic_label();
        let no_ymm = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; tbz x24, 0, =>no_x87);
        self.fx_save_x87(instruction, wide);
        self.code.dynamic_label(no_x87);
        dynasm!(self.code; .arch aarch64; tbz x24, 1, =>no_sse);
        self.fx_save_sse(instruction);
        self.code.dynamic_label(no_sse);
        dynasm!(self.code; .arch aarch64; tbz x24, 2, =>no_ymm);
        self.xsave_ymm(instruction);
        self.code.dynamic_label(no_ymm);
    }

    fn xsave_header(&mut self, instruction: &Instruction) {
        dynasm!(self.code; .arch aarch64; mov x16, x24);
        self.fx_store(instruction, 512, 8);
        for offset in [520, 528, 536, 544, 552, 560, 568] {
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
            self.fx_store(instruction, offset, 8);
        }
    }

    fn xsave_validate_image(&mut self, instruction: &Instruction) {
        self.fx_read(instruction, 512, 8);
        dynasm!(self.code; .arch aarch64; mov x25, x16);
        self.constant(26, !SUPPORTED_XCR0);
        dynasm!(self.code; .arch aarch64; and x26, x25, x26);
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.zero_condition(26, true, true, fault);
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        for offset in [520, 528, 536, 544, 552, 560, 568] {
            self.fx_read(instruction, offset, 8);
            dynasm!(self.code; .arch aarch64; orr x26, x26, x16);
        }
        self.zero_condition(26, true, true, fault);
    }

    fn xsave_restore_features(&mut self, instruction: &Instruction, wide: bool) {
        for bit in 0..3 {
            let initialize = self.code.new_dynamic_label();
            let load = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64;
                tbz x24, bit, =>done;
                tbz x25, bit, =>initialize;
                b =>load;
                =>initialize
            );
            match bit {
                0 => self.xsave_init_x87(),
                1 => self.xsave_init_sse(),
                _ => self.xsave_init_ymm(),
            }
            dynasm!(self.code; .arch aarch64; b =>done; =>load);
            match bit {
                0 => self.fx_restore_x87(instruction, wide),
                1 => self.fx_restore_sse(instruction),
                _ => self.xsave_restore_ymm(instruction),
            }
            self.code.dynamic_label(done);
        }
    }

    fn xsave_ymm(&mut self, instruction: &Instruction) {
        for index in 0..16u8 {
            self.vector_frame_access(16, 16 + index, true);
            self.fx_store_vector(instruction, 576 + u32::from(index) * 16);
        }
    }

    fn xsave_restore_ymm(&mut self, instruction: &Instruction) {
        for index in 0..16u8 {
            self.fx_read_vector(instruction, 576 + u32::from(index) * 16, 16, 1 << 16);
            self.vector_frame_access(16, 16 + index, false);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
    }

    fn xsave_init_ymm(&mut self) {
        for index in 0..16u8 {
            self.vector_zero(16);
            self.vector_frame_access(16, 16 + index, false);
        }
    }

    fn xsave_init_x87(&mut self) {
        self.constant(16, 0x037f | (0xffff_u64 << 32));
        self.store64(16, Frame::X87_STATUS);
        for offset in [Frame::X87_SELECTORS, Frame::X87_IP, Frame::X87_DP] {
            self.store64(31, offset);
        }
        for index in 0..8u32 {
            self.store64(31, Frame::X87 + index * 16);
            self.store64(31, Frame::X87 + index * 16 + 8);
        }
    }

    fn xsave_init_sse(&mut self) {
        self.constant(16, 0x1f80);
        self.store64(16, Frame::MXCSR);
        self.x64_mxcsr_apply();
        for index in 0..16u32 {
            self.code
                .push_u32(0x6e20_1c00 | (index << 16) | (index << 5) | index);
        }
    }
}
