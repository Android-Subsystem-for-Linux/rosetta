//! Advanced SIMD 结构访存保留一条原生指令：Rn 换成映射地址，Rm 换成实际硬件寄存器。

use super::{
    Access, CompileError, Compiler, CrossPrepare, MemoryOperand, SoftMmuAccess, SoftMmuCrossStub,
    address::add_sub_imm,
};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    soft_mmu::{
        SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuStructureDesc,
        TargetSlot,
    },
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

/// 按与 `frontend/a64/structure.rs` 一致的编码规则解析结构访存方向与总传输字节数（1..=64）。
pub(super) fn decode_structure_info(word: u32) -> (bool, u8) {
    let single = word & (1 << 24) != 0;
    let load = word & (1 << 22) != 0;
    let size = (word >> 10) & 3;
    let bytes = if single {
        let opcode = (word >> 13) & 7;
        let count = (((opcode & 1) << 1) | ((word >> 21) & 1)) + 1;
        let element = match opcode >> 1 {
            0 => 1,
            1 => 2,
            2 if size == 0 => 4,
            2 => 8,
            _ => 1 << size,
        };
        count * element
    } else {
        let count = match (word >> 12) & 15 {
            0b0000 | 0b0010 => 4,
            0b0100 | 0b0110 => 3,
            0b0111 => 1,
            _ => 2,
        };
        let quad = word & (1 << 30) != 0;
        count * if quad { 16 } else { 8 }
    };
    (load, bytes as u8)
}

impl Compiler {
    pub(in crate::backend) fn simd_structure(
        &mut self,
        instruction: &Instruction,
        word: u32,
        base: Register,
        advance: Option<Value>,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            return self.simd_structure_soft_mmu(instruction, word, base, advance);
        }
        // 数据在 Q 中，x17 只用于装入保留寄存器中的 Rm。无偏移与立即数后索引
        // 原样保留 Rm 字段（0 或 31）。
        let rm = match advance {
            Some(value @ Value::Register(_)) => u32::from(self.read(value, 17)?),
            _ => (word >> 16) & 31,
        };
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        // SP 基址的原生写回即提交；x16 中的映射地址写回后再提交到 guest 基址。
        let operand = MemoryOperand {
            writeback: (advance.is_some() && rn == 16).then_some(base),
            ..MemoryOperand::direct(0)
        };
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32(word & !((31 << 16) | (31 << 5)) | (rm << 16) | (rn << 5));
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_base(instruction, &operand, &mut bindings)
    }

    fn simd_structure_soft_mmu(
        &mut self,
        instruction: &Instruction,
        word: u32,
        base: Register,
        advance: Option<Value>,
    ) -> Result<(), CompileError> {
        let (is_load, total_bytes) = decode_structure_info(word);
        let base_hw = self.memory_base(Value::Register(base), instruction, Access::Read)?;
        if base_hw != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(base_hw));
        }

        // 若 `base` 与寄存器后索引 `Rm` 均非普通硬件 GPR，借用 1 个临时寄存器暂存 `new_base`。
        let need_borrow = matches!(advance, Some(Value::Register(rm))
            if self.hardware_register(base).is_none()
                && rm != Register::Zero
                && self.hardware_register(rm).is_none());
        let borrow = if need_borrow {
            let avoid = match (base, advance) {
                (Register::Gpr(b), Some(Value::Register(Register::Gpr(r)))) => {
                    (1u32 << b) | (1 << r)
                }
                (Register::Gpr(b), _) => 1u32 << b,
                (_, Some(Value::Register(Register::Gpr(r)))) => 1u32 << r,
                _ => 0,
            };
            let index = (0..31u8)
                .find(|i| {
                    !Self::reserved(*i) && avoid & (1 << i) == 0 && !self.aliases.occupied(*i)
                })
                .ok_or(CompileError::Register)?;
            let saved = self.preserve_temporary(index, 0)?;
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(index),
                    location: saved,
                }],
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            Some((index, saved))
        } else {
            None
        };
        let before: Vec<Binding> = borrow
            .into_iter()
            .map(|(index, location)| Binding {
                register: Register::Gpr(index),
                location,
            })
            .collect();
        let before_layout = if before.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: before.clone(),
                ..Layout::default()
            })
        };
        let fault_point = self.make_point(Pc::Guest(instruction.pc), before_layout, true);
        let next_pc = Pc::Guest(instruction.next_pc());
        let restore_point = self.make_point(next_pc, before_layout, false);
        let restore_label = self.code.new_dynamic_label();

        let cross_label = if total_bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let (wb_target, prepare) = match advance {
                None => (TargetSlot::None, CrossPrepare::None),
                Some(Value::Immediate(n)) => {
                    (self.soft_mmu_wb_slot(base)?, CrossPrepare::Immediate(n))
                }
                Some(Value::Register(rm)) => {
                    (self.soft_mmu_wb_slot(base)?, CrossPrepare::Register(rm))
                }
                Some(Value::GuestPc(v)) => (self.soft_mmu_wb_slot(base)?, CrossPrepare::GuestPc(v)),
            };
            let desc = SoftMmuCrossDesc::encode_structure(SoftMmuStructureDesc {
                has_writeback: advance.is_some(),
                wb_target,
                total_bytes,
                word,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: restore_point,
                resume_label: restore_label,
                desc,
                slow_brk: if is_load {
                    SOFT_MMU_BRK_SLOW_READ
                } else {
                    SOFT_MMU_BRK_SLOW_WRITE
                },
                prepare,
                reload_x16: false,
            });
            Some(cross)
        } else {
            None
        };

        self.emit_soft_mmu_translate(
            total_bytes,
            if is_load {
                SoftMmuAccess::Read
            } else {
                SoftMmuAccess::Write
            },
            cross_label,
            fault_point,
            false,
        );

        // 在快路径访存前准备好后索引写回新基址（不触碰 x16；数据均在 Q 寄存器中）。
        let mut new_base_reg: Option<u8> = None;
        let mut imm_delta: Option<i16> = None;
        match advance {
            None => {}
            Some(Value::Immediate(n)) => {
                let delta = n as i16;
                if self.hardware_register(base).is_some() || base == Register::Sp {
                    imm_delta = Some(delta);
                } else {
                    let hw = self.read(Value::Register(base), 17)?;
                    self.code.push_u32(add_sub_imm(
                        false,
                        17,
                        u32::from(hw),
                        u32::from(delta.unsigned_abs()),
                        false,
                    ));
                    new_base_reg = Some(17);
                }
            }
            Some(Value::Register(rm)) => {
                if let Some((tmp, _)) = borrow {
                    let b = self.read(Value::Register(base), tmp)?;
                    let r = self.read(Value::Register(rm), 17)?;
                    dynasm!(self.code; .arch aarch64; add X(tmp), X(b), X(r));
                    new_base_reg = Some(tmp);
                } else if let Some(b_hw) = self.hardware_register(base) {
                    let r_hw = self.read(Value::Register(rm), 17)?;
                    if r_hw == 31 {
                        dynasm!(self.code; .arch aarch64; mov x17, X(b_hw));
                    } else {
                        dynasm!(self.code; .arch aarch64; add x17, X(b_hw), X(r_hw));
                    }
                    new_base_reg = Some(17);
                } else {
                    let r_hw = match rm {
                        Register::Zero => 31,
                        _ => self
                            .hardware_register(rm)
                            .expect("non-borrowed rm hardware"),
                    };
                    let b_hw = self.read(Value::Register(base), 17)?;
                    if r_hw != 31 {
                        dynasm!(self.code; .arch aarch64; add x17, X(b_hw), X(r_hw));
                    } else if b_hw != 17 {
                        dynasm!(self.code; .arch aarch64; mov x17, X(b_hw));
                    }
                    new_base_reg = Some(17);
                }
            }
            Some(Value::GuestPc(_)) => {
                return Err(CompileError::Unsupported("simd structure guest pc advance"));
            }
        }

        // 剥离后索引位（bit 23）与 Rm 字段（bits 20..16），使原生指令只按 `[x16]` 传输而不改 `x16`。
        let stripped = (word & !((1 << 23) | (31 << 16) | (31 << 5))) | (16 << 5);
        self.restore_point(fault_point);
        self.code.push_u32(stripped);

        let mut bindings = before;
        if let Some(delta) = imm_delta {
            if let Some(hw) = self.hardware_register(base) {
                bindings.push(Binding {
                    register: base,
                    location: Location::Displaced {
                        hardware: hw,
                        delta: i64::from(delta),
                    },
                });
                self.memory_checkpoint(instruction, &bindings);
                self.code.push_u32(Self::add_immediate(hw, delta));
            } else {
                bindings.push(Binding {
                    register: Register::Sp,
                    location: Location::DisplacedSp(i64::from(delta)),
                });
                self.memory_checkpoint(instruction, &bindings);
                self.code.push_u32(add_sub_imm(
                    false,
                    31,
                    31,
                    u32::from(delta.unsigned_abs()),
                    false,
                ));
            }
            bindings.retain(|binding| binding.register != base);
            self.memory_checkpoint(instruction, &bindings);
        } else if let Some(reg) = new_base_reg {
            bindings.push(Binding {
                register: base,
                location: Location::Hardware(reg),
            });
            self.memory_checkpoint(instruction, &bindings);
            self.write(base, reg, Width::Double)?;
            bindings.retain(|binding| binding.register != base);
            self.memory_checkpoint(instruction, &bindings);
        } else {
            self.memory_checkpoint(instruction, &bindings);
        }
        self.code.dynamic_label(restore_label);
        self.restore_point(restore_point);
        if let Some((index, saved)) = borrow {
            self.restore_temporary(index, saved);
            self.checkpoint(next_pc, 0, false);
        }
        Ok(())
    }
}
