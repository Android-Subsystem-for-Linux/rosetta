//! x87 控制字、状态字与 legacy 环境的真实读写。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_mxcsr(
        &mut self,
        instruction: &Instruction,
        store: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, 4)? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, 4)? {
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
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_control(
        &mut self,
        instruction: &Instruction,
        store: bool,
        environment: bool,
        size16: bool,
        address: Address,
    ) -> Result<(), CompileError> {
        let bytes = if !environment {
            2
        } else if size16 {
            14
        } else {
            28
        };
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if store {
            if environment {
                self.fp_store_environment(instruction, size16);
                // Intel SDM Vol. 2A FSTENV/FNSTENV：保存环境后屏蔽全部 6 个 x87 异常。
                self.load64(16, Frame::X87_STATUS);
                dynasm!(self.code; .arch aarch64; orr x16, x16, 0x3f);
                self.store64(16, Frame::X87_STATUS);
            } else {
                self.load64(16, Frame::X87_STATUS);
                self.fx_store(instruction, 0, 2);
            }
        } else if environment {
            // 跨页读故障须保持 FPU 现场不变：先探查首尾字节确认可读再覆写 Frame。
            self.fx_read(instruction, 0, 1);
            self.fx_read(instruction, u32::from(bytes) - 1, 1);
            self.fp_load_environment(instruction, size16);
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
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_x87_save_state(
        &mut self,
        instruction: &Instruction,
        address: Address,
        size16: bool,
    ) -> Result<(), CompileError> {
        let env_bytes = if size16 { 14u32 } else { 28u32 };
        let total = (env_bytes + 80) as u8;
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(total))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, total)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.fp_store_environment(instruction, size16);
        for index in 0..8u32 {
            self.fx_x87_slot_address(index);
            dynasm!(self.code; .arch aarch64;
                ldr x16, [x17];
                ldrh w26, [x17, 8]
            );
            self.fx_store(instruction, env_bytes + index * 10, 8);
            dynasm!(self.code; .arch aarch64; mov x16, x26);
            self.fx_store(instruction, env_bytes + index * 10 + 8, 2);
        }
        // 全部字节落盘后才按 FNINIT 重置 FPU，任一写故障都保持原 FPU 现场不变。
        self.fp_init_state();
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_x87_restore_state(
        &mut self,
        instruction: &Instruction,
        address: Address,
        size16: bool,
    ) -> Result<(), CompileError> {
        let env_bytes = if size16 { 14u32 } else { 28u32 };
        let total = (env_bytes + 80) as u8;
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(total))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, total)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.fx_read(instruction, 0, 1);
        self.fx_read(instruction, u32::from(total) - 1, 1);
        self.fp_load_environment(instruction, size16);
        for index in 0..8u32 {
            self.fx_read(instruction, env_bytes + index * 10, 8);
            dynasm!(self.code; .arch aarch64; mov x24, x16);
            self.fx_read(instruction, env_bytes + index * 10 + 8, 2);
            self.fx_x87_slot_address(index);
            dynasm!(self.code; .arch aarch64;
                str x24, [x17];
                strh w16, [x17, 8];
                strh wzr, [x17, 10];
                str wzr, [x17, 12]
            );
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_status(
        &mut self,
        instruction: &Instruction,
        destination: Option<Register>,
        address: Option<Address>,
    ) -> Result<(), CompileError> {
        if let Some(address) = address {
            if self.is_soft_mmu(instruction.pc) {
                if !self.x64_guest_address(instruction, address, 2)? {
                    return Ok(());
                }
            } else if !self.x64_memory_address(instruction, address, 2)? {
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
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_fp_init(&mut self, instruction: &Instruction) {
        self.fp_init_state();
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }

    fn fp_init_state(&mut self) {
        self.constant(16, 0x037f | (0xffff_u64 << 32));
        self.store64(16, Frame::X87_STATUS);
        self.constant(16, 0);
        for offset in [Frame::X87_SELECTORS, Frame::X87_IP, Frame::X87_DP] {
            self.store64(16, offset);
        }
    }

    /// 32 位保护模式 28 B 布局（Intel SDM Vol. 1 Fig. 8-10）：
    /// FCW@0(2), FSW@4(2), FTW@8(2), FIP@12(4), FCS@16(2), FOP@18(2), FDP@20(4), FDS@24(2)。
    /// `size16` 14 B 布局：FCW@0(2), FSW@2(2), FTW@4(2), FIP@6(2), FCS@8(2), FDP@10(2), FDS@12(2)。
    fn fp_store_environment(&mut self, instruction: &Instruction, size16: bool) {
        if size16 {
            for (offset, shift) in [(0, 0), (2, 16), (4, 32)] {
                self.load64(16, Frame::X87_STATUS);
                if shift != 0 {
                    dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
                }
                self.fx_store(instruction, offset, 2);
            }
            for (source, offset) in [(Frame::X87_IP, 6), (Frame::X87_DP, 10)] {
                self.load64(16, source);
                self.fx_store(instruction, offset, 2);
            }
            for (offset, shift) in [(8, 0), (12, 16)] {
                self.load64(16, Frame::X87_SELECTORS);
                if shift != 0 {
                    dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
                }
                self.fx_store(instruction, offset, 2);
            }
            return;
        }
        for (offset, shift) in [(0, 0), (4, 16), (8, 32), (18, 48)] {
            self.load64(16, Frame::X87_STATUS);
            if shift != 0 {
                dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
            }
            self.fx_store(instruction, offset, 2);
        }
        for (source, offset) in [(Frame::X87_IP, 12), (Frame::X87_DP, 20)] {
            self.load64(16, source);
            self.fx_store(instruction, offset, 4);
        }
        for (offset, shift) in [(16, 0), (24, 16)] {
            self.load64(16, Frame::X87_SELECTORS);
            if shift != 0 {
                dynasm!(self.code; .arch aarch64; lsr x16, x16, shift);
            }
            self.fx_store(instruction, offset, 2);
        }
    }

    fn fp_load_environment(&mut self, instruction: &Instruction, size16: bool) {
        let (fsw_off, ftw_off, ip_off, cs_off, dp_off, ds_off, ptr_bytes) = if size16 {
            (2, 4, 6, 8, 10, 12, 2u8)
        } else {
            (4, 8, 12, 16, 20, 24, 4u8)
        };
        self.fx_read(instruction, 0, 2);
        dynasm!(self.code; .arch aarch64; fmov d17, x16);
        self.fx_read(instruction, fsw_off, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 16;
            fmov d17, x17
        );
        self.fx_read(instruction, ftw_off, 2);
        dynasm!(self.code; .arch aarch64;
            fmov x17, d17;
            orr x17, x17, x16, lsl 32;
            fmov d17, x17
        );
        if !size16 {
            self.fx_read(instruction, 18, 2);
            dynasm!(self.code; .arch aarch64;
                fmov x17, d17;
                orr x17, x17, x16, lsl 48
            );
        } else {
            dynasm!(self.code; .arch aarch64; fmov x17, d17);
        }
        self.store64(17, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.fp_load_pointer(instruction, ip_off, ptr_bytes, Frame::X87_IP);
        self.fp_load_selectors(instruction, cs_off, false);
        self.fp_load_pointer(instruction, dp_off, ptr_bytes, Frame::X87_DP);
        self.fp_load_selectors(instruction, ds_off, true);
    }

    fn fp_load_pointer(
        &mut self,
        instruction: &Instruction,
        offset: u32,
        bytes: u8,
        destination: u32,
    ) {
        self.fx_read(instruction, offset, bytes);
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
            dynasm!(self.code; .arch aarch64; and x17, x17, 0xffff);
        } else {
            dynasm!(self.code; .arch aarch64; and x17, x17, 0xffff_ffff_ffff_0000);
        }
        dynasm!(self.code; .arch aarch64; orr x16, x16, x17);
        self.store64(16, Frame::X87_SELECTORS);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }
}
