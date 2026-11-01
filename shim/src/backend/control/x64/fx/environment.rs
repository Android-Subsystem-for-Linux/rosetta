//! x87 控制字、状态字与 legacy 环境的真实读写。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_mxcsr(
        &mut self,
        instruction: &Instruction,
        store: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        if !self.x64_memory_address(instruction, address, 4)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if store {
            self.load64(16, Frame::MXCSR);
            self.fx_store(instruction, 0, 4);
        } else {
            self.fx_read(instruction, 0, 4);
            self.validate_mxcsr(instruction);
            self.store64(16, Frame::MXCSR);
            self.x64_mxcsr_apply();
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_control(
        &mut self,
        instruction: &Instruction,
        store: bool,
        environment: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        let bytes = if environment { 28 } else { 2 };
        if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if store {
            if environment {
                self.fp_store_environment(instruction);
            } else {
                self.load64(16, Frame::X87_STATUS);
                self.fx_store(instruction, 0, 2);
            }
        } else if environment {
            self.fp_load_environment(instruction);
        } else {
            self.fx_read(instruction, 0, 2);
            self.load64(17, Frame::X87_STATUS);
            dynasm!(self.code; .arch aarch64;
                and x17, x17, 0xffff_ffff_ffff_0000;
                orr x16, x16, x17
            );
            self.store64(16, Frame::X87_STATUS);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_status(
        &mut self,
        instruction: &Instruction,
        destination: Option<Register>,
        address: Option<Address>,
    ) -> Result<(), CompileError> {
        if let Some(address) = address {
            if !self.x64_memory_address(instruction, address, 2)? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x23, x16);
        }
        self.load64(16, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; lsr x16, x16, 16);
        if address.is_some() {
            self.fx_store(instruction, 0, 2);
        } else if let Some(destination) = destination {
            self.write(destination, 16, Width::Half)?;
        } else {
            return Err(CompileError::Register);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_init(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        self.constant(16, 0x037f | (0xffff_u64 << 32));
        self.store64(16, Frame::X87_STATUS);
        self.constant(16, 0);
        for offset in [Frame::X87_SELECTORS, Frame::X87_IP, Frame::X87_DP] {
            self.store64(16, offset);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn fp_store_environment(&mut self, instruction: &Instruction) {
        for (offset, shift) in [(0, 0), (2, 16), (4, 32), (12, 48)] {
            self.load64(16, Frame::X87_STATUS);
            if shift != 0 {
                dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
            }
            self.fx_store(instruction, offset, 2);
        }
        for (source, offset) in [(Frame::X87_IP, 6), (Frame::X87_DP, 14)] {
            self.load64(16, source);
            self.fx_store(instruction, offset, 4);
        }
        for (offset, shift) in [(10, 0), (18, 16)] {
            self.load64(16, Frame::X87_SELECTORS);
            if shift != 0 {
                dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
            }
            self.fx_store(instruction, offset, 2);
        }
    }

    fn fp_load_environment(&mut self, instruction: &Instruction) {
        self.fx_read(instruction, 0, 2);
        dynasm!(self.code; .arch aarch64; fmov d17, x16);
        self.fx_read(instruction, 2, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 16;
            fmov d17, x17
        );
        self.fx_read(instruction, 4, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 32;
            fmov d17, x17
        );
        self.fx_read(instruction, 12, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 48
        );
        self.store64(17, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.fp_load_pointer(instruction, 6, Frame::X87_IP);
        self.fp_load_selectors(instruction, 10, false);
        self.fp_load_pointer(instruction, 14, Frame::X87_DP);
        self.fp_load_selectors(instruction, 18, true);
    }

    fn fp_load_pointer(&mut self, instruction: &Instruction, offset: u32, destination: u32) {
        self.fx_read(instruction, offset, 4);
        self.store64(16, destination);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn fp_load_selectors(&mut self, instruction: &Instruction, offset: u32, high: bool) {
        self.fx_read(instruction, offset, 2);
        if high {
            dynasm!(self.code; .arch aarch64; lsl x16, x16, 16);
        }
        self.load64(17, Frame::X87_SELECTORS);
        if high {
            dynasm!(self.code; .arch aarch64; and x17, x17, 0xffff_ffff);
        } else {
            dynasm!(self.code; .arch aarch64; and x17, x17, 0xffff_ffff_ffff_0000);
        }
        dynasm!(self.code; .arch aarch64; orr x16, x16, x17);
        self.store64(16, Frame::X87_SELECTORS);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }
}
