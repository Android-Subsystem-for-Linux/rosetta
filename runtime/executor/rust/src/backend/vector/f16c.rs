//! F16C `VCVTPH2PS`/`VCVTPS2PH` 发射器：ARMv8.0 原生 FCVTL/FCVTN 快路径 + 纯 Rust 精确 Helper。
use super::upper::VectorState;
use super::*;
use crate::{
    helpers::{self, HelperId},
    recovery::Location,
};

impl Compiler {
    /// 精确 `VCVTPH2PS`（`!x64_fast_nan`）：单次冷 Helper 处理 128/256 位全部 lane 与 `#XM`。
    pub(super) fn vector_f16_unpack_precise(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        wide: bool,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        let src_idx = match source {
            VectorSource::Register(reg) => {
                self.vector_index(reg)?;
                reg
            }
            VectorSource::Memory { address, .. } => {
                let load_width = if wide {
                    SimdWidth::Quad
                } else {
                    SimdWidth::Double
                };
                let Some(access) =
                    self.vector_access(instruction, address, load_width.bytes(), false)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, load_width, access);
                16
            }
        };
        let args = helpers::f16c::encode_args(false, wide, false, destination, src_idx, 0);
        self.constant(23, args);
        self.emit_fp_helper_call(
            instruction,
            HelperId::F16Convert,
            Pc::Guest(instruction.next_pc_for(self.isa)),
            0,
        );
        Ok(())
    }

    pub(in crate::backend) fn x64_f16_pack(
        &mut self,
        instruction: &Instruction,
        destination: VectorDestination,
        source: u8,
        control: u8,
        wide: bool,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported("F16C requires x86/x64 source"));
        }
        self.vector_index(source)?;
        if let VectorDestination::Register(dst) = destination {
            self.vector_index(dst)?;
        }
        let fast = self.x64_fast_nan && self.x64_fast_round.float_to_integer();
        if fast {
            self.x64_f16_pack_fast(instruction, destination, source, control, wide)
        } else {
            self.x64_f16_pack_precise(instruction, destination, source, control, wide)
        }
    }

    fn x64_f16_pack_fast(
        &mut self,
        instruction: &Instruction,
        destination: VectorDestination,
        source: u8,
        control: u8,
        wide: bool,
    ) -> Result<(), CompileError> {
        let override_rc = control & 4 == 0;
        if override_rc {
            // 临时覆盖 FPCR.RMode（x86 imm8[1:0] bit 互换到 ARM64 bits 23:22）并登记恢复点。
            self.code.push_u32(0xd53b_4418); // mrs x24, fpcr
            let saved = self.layout(Layout {
                fpcr: Some(Location::Hardware(24)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), saved, false);
            let arm_rmode = (u32::from(control & 1) << 23) | (u32::from((control >> 1) & 1) << 22);
            self.constant(17, 0x00c0_0000);
            dynasm!(self.code; .arch aarch64; bic x16, x24, x17);
            if arm_rmode != 0 {
                self.constant(17, u64::from(arm_rmode));
                dynasm!(self.code; .arch aarch64; orr x16, x16, x17);
            }
            self.code.push_u32(0xd51b_4410); // msr fpcr, x16
        }
        // FCVTN v16.4h, v(source).4s (Q=0, sz=0: 0x0e21_6800)
        self.code
            .push_u32(0x0e21_6800 | (u32::from(source) << 5) | 16);
        if wide {
            self.vector_frame_access(17, 16 + source, true);
            // FCVTN2 v16.8h, v17.4s (Q=1, sz=0: 0x4e21_6800)
            self.code.push_u32(0x4e21_6800 | (17 << 5) | 16);
        }
        if override_rc {
            self.code.push_u32(0xd51b_4418); // msr fpcr, x24
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        match destination {
            VectorDestination::Register(dst) => {
                // 先切入 narrow 视图：写完低 128 位后立即切到 next_pc 并附带 clear_vectors，
                // 避免 dst == source 时异步信号落在此窗口后重做把 f16 当 f32 再转一次。
                self.vector_state = VectorState::narrow(self.isa, instruction, Some(dst));
                self.vector_move(dst, 16, SimdWidth::Quad)?;
                self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
                self.vector_zero(17);
                self.vector_frame_access(17, 16 + dst, false);
                self.vector_state = VectorState::default();
                self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
                Ok(())
            }
            VectorDestination::Memory(address) => {
                self.x64_f16_store_memory(instruction, address, wide, false)
            }
        }
    }

    fn x64_f16_pack_precise(
        &mut self,
        instruction: &Instruction,
        destination: VectorDestination,
        source: u8,
        control: u8,
        wide: bool,
    ) -> Result<(), CompileError> {
        let (memory_dest, dst_idx) = match destination {
            VectorDestination::Register(dst) => (false, dst),
            VectorDestination::Memory(_) => (true, 16),
        };
        let args = helpers::f16c::encode_args(true, wide, memory_dest, dst_idx, source, control);
        self.constant(23, args);
        let ok_pc = if memory_dest {
            Pc::Guest(instruction.pc)
        } else {
            Pc::Guest(instruction.next_pc_for(self.isa))
        };
        self.emit_fp_helper_call(instruction, HelperId::F16Convert, ok_pc, 0);
        if let VectorDestination::Memory(address) = destination {
            // Helper 将结果留在 q16、MXCSR 标志留在 x23（尚未写 Frame），先搬至 x24 避开地址计算。
            dynasm!(self.code; .arch aarch64; mov x24, x23);
            self.x64_f16_store_memory(instruction, address, wide, true)?;
        }
        Ok(())
    }

    fn x64_f16_store_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        wide: bool,
        commit_status: bool,
    ) -> Result<(), CompileError> {
        let store_width = if wide {
            SimdWidth::Quad
        } else {
            SimdWidth::Double
        };
        if !self.vector_address(instruction, address, store_width.bytes(), false)? {
            return Ok(());
        }
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let post_layout = if commit_status {
            self.layout(Layout {
                complete_vector: Some(Box::new(VectorCompletion::FpResult {
                    destination: 0,
                    source: 0,
                    status: Location::Hardware(24),
                })),
                ..Layout::default()
            })
        } else {
            0
        };
        if self.is_soft_mmu(instruction.pc) {
            self.x64_soft_mmu_simd_store_ea(instruction, store_width, 16, 0, next_pc, post_layout);
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            self.emit_x64_simd_store(instruction.pc, store_width, 16, 16);
            self.checkpoint(next_pc, post_layout, false);
        }
        if commit_status {
            dynasm!(self.code; .arch aarch64; mov x16, x24);
            self.vector_fp_status_commit();
            self.checkpoint(next_pc, 0, false);
        }
        Ok(())
    }
}
