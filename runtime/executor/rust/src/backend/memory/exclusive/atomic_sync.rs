//! A64 独占区 `AtomicSync` 回退路径的 `STXR`/`STXP` 发射（串行区内退化为普通 Soft-MMU 写）。

use super::super::{
    Access, CompileError, Compiler, SoftMmuAccess,
    address::{PAIR_SIGNED_OFFSET, mem_uimm12_fields, pair_fields},
};
use crate::{
    backend::control::range::ConditionalBranch,
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(super) fn exclusive_store_atomic_sync(
        &mut self,
        instruction: &Instruction,
        status: Register,
        source: Register,
        base: Register,
        width: Width,
        release: bool,
    ) -> Result<(), CompileError> {
        let bytes = width.bits() / 8;
        let failed = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let unaligned = (bytes > 1).then(|| self.code.new_dynamic_label());
        self.load64(16, Frame::SOFT_MMU_VAL + 8);
        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 16,
                wide: true,
                nonzero: false,
            },
            failed,
        );
        let hw = self.memory_base(
            Value::Register(base),
            instruction,
            Access::Write(Value::Register(source)),
        )?;
        if hw != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(hw));
        }
        let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Write, None, fault_point, false);
        if let Some(unaligned_label) = unaligned {
            dynasm!(self.code; .arch aarch64; and x17, x16, u64::from(bytes - 1));
            self.conditional_branch(
                ConditionalBranch::Zero {
                    register: 17,
                    wide: true,
                    nonzero: true,
                },
                unaligned_label,
            );
        }
        let data = self.read(Value::Register(source), 17)?;
        self.restore_point(fault_point);
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(if release {
            0x089f_fc00 | (size << 30) | (16 << 5) | u32::from(data)
        } else {
            mem_uimm12_fields(0, 16) | (size << 30) | u32::from(data)
        });
        let committed = if status == Register::Zero {
            Vec::new()
        } else {
            vec![Binding {
                register: status,
                location: Location::Constant(0),
            }]
        };
        self.memory_checkpoint(instruction, &committed);
        self.store64(31, Frame::SOFT_MMU_VAL + 8);
        if status != Register::Zero {
            self.write(status, 31, Width::Word)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failed);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if status != Register::Zero {
            dynasm!(self.code; .arch aarch64; mov w16, 1);
            self.write(status, 16, Width::Word)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        if let Some(unaligned_label) = unaligned {
            dynasm!(self.code; .arch aarch64; b =>done; =>unaligned_label);
            self.restore_point(fault_point);
            self.emit_stxr(width, release, 17, 16, 31);
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(super) fn exclusive_store_pair_atomic_sync(
        &mut self,
        instruction: &Instruction,
        status: Register,
        sources: [Register; 2],
        base: Register,
        width: Width,
        release: bool,
    ) -> Result<(), CompileError> {
        let total_bytes = (width.bits() / 8) * 2;
        let failed = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let unaligned = self.code.new_dynamic_label();
        self.load64(16, Frame::SOFT_MMU_VAL + 8);
        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 16,
                wide: true,
                nonzero: false,
            },
            failed,
        );
        let hw = self.memory_base(
            Value::Register(base),
            instruction,
            Access::Write(Value::Register(sources[0])),
        )?;
        if hw != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(hw));
        }
        let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
        self.emit_soft_mmu_translate(total_bytes, SoftMmuAccess::Write, None, fault_point, false);
        dynasm!(self.code; .arch aarch64; and x17, x16, u64::from(total_bytes - 1));
        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 17,
                wide: true,
                nonzero: true,
            },
            unaligned,
        );
        let mut avoid = 0u32;
        for register in [status, sources[0], sources[1], base] {
            if let Register::Gpr(index) = register {
                avoid |= 1 << index;
            }
        }
        let mut saved: Vec<(u8, Location)> = Vec::new();
        let mut before: Vec<Binding> = Vec::new();
        let data0 = if let Some(index) = self.direct_exclusive_reg(sources[0]) {
            index
        } else {
            self.read(Value::Register(sources[0]), 17)?
        };
        let data1 = if sources[1] == sources[0] {
            data0
        } else if let Some(index) = self.direct_exclusive_reg(sources[1]) {
            index
        } else if data0 != 17 {
            self.read(Value::Register(sources[1]), 17)?
        } else {
            let index = self.borrow_exclusive_temp(instruction, avoid, &mut saved, &mut before)?;
            self.read(Value::Register(sources[1]), index)?
        };
        if release {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        let layout = self.layout(Layout {
            bindings: before.clone(),
            ..Layout::default()
        });
        let store_point = self.make_point(Pc::Guest(instruction.pc), layout, true);
        self.restore_point(store_point);
        let opc = if width == Width::Double { 2u32 } else { 0u32 };
        self.code.push_u32(
            pair_fields(0, PAIR_SIGNED_OFFSET, 16)
                | (opc << 30)
                | (u32::from(data1) << 10)
                | u32::from(data0),
        );
        let mut after = before;
        if status != Register::Zero {
            after.push(Binding {
                register: status,
                location: Location::Constant(0),
            });
        }
        self.memory_checkpoint(instruction, &after);
        self.store64(31, Frame::SOFT_MMU_VAL + 8);
        if status != Register::Zero {
            self.write(status, 31, Width::Word)?;
            after.retain(|binding| binding.register != status);
            self.memory_checkpoint(instruction, &after);
        }
        for (index, location) in saved.into_iter().rev() {
            self.restore_temporary(index, location);
            after.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &after);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failed);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if status != Register::Zero {
            dynasm!(self.code; .arch aarch64; mov w16, 1);
            self.write(status, 16, Width::Word)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>unaligned);
        self.restore_point(fault_point);
        self.emit_stxp(width, release, 17, 16, 31, 31);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
