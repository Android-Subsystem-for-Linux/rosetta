//! GPR 成对访存保留一条原生指令；只在 scratch 不足时借用一个普通寄存器。

use super::{
    Access, CompileError, Compiler, CrossPrepare, SoftMmuAccess, SoftMmuCrossStub,
    address::{PAIR_SIGNED_OFFSET, pair_fields},
    commit::SoftMmuWriteback,
};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    soft_mmu::{
        SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuExt,
        SoftMmuNormalDesc, SoftMmuOp, TargetSlot,
    },
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(in crate::backend) fn memory_pair(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        registers: [Register; 2],
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
    ) -> Result<(), CompileError> {
        let load = direction == MemoryDirection::Load;
        let opc = match (width, extension) {
            (Width::Word, LoadExtension::Zero) => 0,
            (Width::Double, LoadExtension::Zero) => 2,
            (Width::Word, LoadExtension::Sign(Width::Double)) if load => 1,
            _ => return Err(CompileError::Unsupported("GPR pair transfer width")),
        };
        if self.isa != Isa::A64 || load && registers[0] == registers[1] {
            return Err(CompileError::Unsupported("GPR pair transfer"));
        }
        for register in registers {
            if !matches!(register, Register::Zero | Register::Gpr(0..=30)) {
                return Err(CompileError::Register);
            }
        }
        if self.is_soft_mmu(instruction.pc) {
            return self.memory_pair_soft_mmu(
                instruction,
                load,
                opc,
                registers,
                address,
                width,
                extension,
            );
        }
        // SP 故障出口使用 canonical 状态，必须在借用普通寄存器前检查。
        let sources: &[Register] = if load { &[] } else { &registers };
        let operand = self.pair_address(address, width.bits() / 8, instruction, sources)?;
        let (addr_base, addr_index) = match address {
            MemoryAddress::Offset(address) => (
                match address.base {
                    Value::Register(register) => Some(register),
                    _ => None,
                },
                address.index.map(|index| index.register),
            ),
            MemoryAddress::Indexed { base, .. } => (Some(base), None),
        };
        let protected = registers.map(|register| {
            matches!(register, Register::Gpr(_))
                && (self.hardware_register(register).is_none()
                    || (load
                        && self.aliased(register).is_some()
                        && !operand.original_base
                        && (addr_base == Some(register) || addr_index == Some(register))))
        });
        let two_protected = protected == [true, true] && registers[0] != registers[1];
        let borrow = (two_protected && (!load || operand.writeback.is_some()))
            .then(|| self.pair_scratch(registers, address));
        let mut before = Vec::new();
        let mut saved_borrow = None;
        if let Some(index) = borrow {
            let location = self.preserve_temporary(index, 0)?;
            saved_borrow = Some(location);
            before.push(Binding {
                register: Register::Gpr(index),
                location,
            });
        }
        let mut fault_bindings = before.clone();
        if load {
            fault_bindings.extend(self.load_fault_bindings(&registers, address, &operand)?);
        }
        let before_layout = self.access_layout(fault_bindings, &operand);
        self.checkpoint(Pc::Guest(instruction.pc), before_layout, false);
        let mut targets = [0u8; 2];
        for slot in 0..2 {
            targets[slot] = match registers[slot] {
                Register::Zero => 31,
                register if !protected[slot] => {
                    self.hardware_register(register).expect("direct pair gpr")
                }
                _ if two_protected => {
                    if let Some(borrow) = borrow {
                        [17, borrow][slot]
                    } else {
                        // 无写回 load 的地址最后一次使用在同一条 LDP 中，
                        // Rn 与 Rt 无写回重叠合法，之后 x16 可以承载结果。
                        [16, 17][slot]
                    }
                }
                _ => 17,
            };
            if !load && protected[slot] && (slot == 0 || registers[slot] != registers[0]) {
                let source = self.read(Value::Register(registers[slot]), targets[slot])?;
                if source != targets[slot] {
                    let target = targets[slot];
                    dynasm!(self.code; .arch aarch64; mov X(target), X(source));
                }
            }
        }
        self.checkpoint(Pc::Guest(instruction.pc), before_layout, true);
        self.code.push_u32(
            operand.fields
                | (opc << 30)
                | (u32::from(load) << 22)
                | (u32::from(targets[1]) << 10)
                | u32::from(targets[0]),
        );
        let mut after = before;
        after.extend(operand.committed_bindings());
        if load {
            for slot in 0..2 {
                if protected[slot] {
                    after.push(Binding {
                        register: registers[slot],
                        location: Location::Hardware(targets[slot]),
                    });
                }
            }
        }
        self.memory_checkpoint(instruction, &after);
        self.commit_base(instruction, &operand, &mut after)?;
        if load {
            for slot in 0..2 {
                if protected[slot] {
                    // 原生 LDP W 已清高位，LDPSW 已扩为 X；直接保存完整值。
                    // 避免通用 Word 写回使用 x17，覆盖另一项尚未提交的结果。
                    self.write(registers[slot], targets[slot], Width::Double)?;
                    after.retain(|binding| binding.register != registers[slot]);
                    self.memory_checkpoint(instruction, &after);
                }
            }
        }
        if let Some(index) = borrow {
            self.restore_temporary(index, saved_borrow.expect("saved pair temporary"));
            after.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &after);
        }
        if let Some(base) = operand.cached_base
            && !protected[0]
            && !protected[1]
            && registers.iter().all(|&register| {
                matches!(register, Register::Zero) || self.ordinary_a64_gpr(register).is_some()
            })
            && (!load
                || registers
                    .iter()
                    .all(|&register| self.hardware_register(register) != Some(base)))
        {
            self.a64_mapped_base = Some(base);
        }
        Ok(())
    }

    fn pair_scratch(&self, registers: [Register; 2], address: MemoryAddress) -> u8 {
        let mut touched = registers.into_iter().chain(
            match address {
                MemoryAddress::Offset(address) => [
                    match address.base {
                        Value::Register(register) => Some(register),
                        _ => None,
                    },
                    address.index.map(|index| index.register),
                ],
                MemoryAddress::Indexed { base, .. } => [Some(base), None],
            }
            .into_iter()
            .flatten(),
        );
        let mask = touched
            .by_ref()
            .fold(0u32, |mask, register| match register {
                Register::Gpr(index) => mask | (1 << index),
                _ => mask,
            });
        (0..31)
            .find(|index| {
                !Self::reserved(*index)
                    && mask & (1 << index) == 0
                    && !self.aliases.occupied(*index)
            })
            .expect("two data registers and one address cannot exhaust ordinary GPRs")
    }

    fn memory_pair_soft_mmu(
        &mut self,
        instruction: &Instruction,
        load: bool,
        opc: u32,
        registers: [Register; 2],
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
    ) -> Result<(), CompileError> {
        let elem_bytes = width.bits() / 8;
        let total_bytes = elem_bytes * 2;
        if let MemoryAddress::Indexed { offset, .. } = address {
            let scale = i64::from(elem_bytes);
            if i64::from(offset) % scale != 0 || !(-64..=63).contains(&(i64::from(offset) / scale))
            {
                return Err(CompileError::Unsupported("indexed pair memory address"));
            }
        }
        let addr = self.soft_mmu_guest_address(address, instruction, Access::Read)?;
        let protected = registers.map(|register| {
            matches!(register, Register::Gpr(_))
                && (self.hardware_register(register).is_none()
                    || (load
                        && (addr.base_reg == Some(register) || addr.index_reg == Some(register))))
        });
        let two_protected = protected == [true, true] && registers[0] != registers[1];
        let mut saved_borrows: Vec<(u8, Location)> = Vec::new();
        let mut before: Vec<Binding> = Vec::new();
        let mut avoid_mask = 0u32;
        for reg in [
            Some(registers[0]),
            Some(registers[1]),
            addr.base_reg,
            addr.index_reg,
        ]
        .into_iter()
        .flatten()
        {
            if let Register::Gpr(index) = reg {
                avoid_mask |= 1 << index;
            }
        }
        let mut borrow_reg = |compiler: &mut Self, avoid: &mut u32| -> Result<u8, CompileError> {
            let index = (0..31u8)
                .find(|index| {
                    !Self::reserved(*index)
                        && *avoid & (1 << index) == 0
                        && !compiler.aliases.occupied(*index)
                })
                .ok_or(CompileError::Register)?;
            *avoid |= 1 << index;
            let lane = saved_borrows.len() as u8;
            let location = compiler.preserve_temporary(index, lane)?;
            saved_borrows.push((index, location));
            before.push(Binding {
                register: Register::Gpr(index),
                location,
            });
            let layout = compiler.layout(Layout {
                bindings: before.clone(),
                ..Layout::default()
            });
            compiler.checkpoint(Pc::Guest(instruction.pc), layout, false);
            Ok(index)
        };

        let store_borrow = (!load && two_protected)
            .then(|| borrow_reg(self, &mut avoid_mask))
            .transpose()?;
        let x17_busy = protected[0] || protected[1];
        let wb = match addr.writeback {
            Some((base, delta, _)) if delta != 0 => {
                if let Some(hardware) = self.hardware_register(base) {
                    SoftMmuWriteback::HwGpr {
                        base,
                        hardware,
                        delta,
                    }
                } else if base == Register::Sp {
                    SoftMmuWriteback::Sp { delta }
                } else if !x17_busy {
                    SoftMmuWriteback::Register {
                        base,
                        reg: 17,
                        delta,
                    }
                } else {
                    let reg = borrow_reg(self, &mut avoid_mask)?;
                    SoftMmuWriteback::Register { base, reg, delta }
                }
            }
            _ => SoftMmuWriteback::None,
        };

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
        let cross_label = self.code.new_dynamic_label();

        let (wb_target, wb_is_pre, wb_delta) = match addr.writeback {
            Some((base, offset, mode)) if offset != 0 => (
                self.soft_mmu_wb_slot(base)?,
                mode == IndexMode::Pre,
                if mode == IndexMode::Pre { 0 } else { offset },
            ),
            _ => (TargetSlot::None, false, 0),
        };
        let (target0, target1) = if load {
            (
                self.soft_mmu_load_slot(registers[0], Width::Double)?,
                self.soft_mmu_load_slot(registers[1], Width::Double)?,
            )
        } else {
            (
                self.soft_mmu_store_slot(registers[0])?,
                self.soft_mmu_store_slot(registers[1])?,
            )
        };
        let ext = if extension == LoadExtension::Sign(Width::Double) {
            SoftMmuExt::Sign64
        } else {
            SoftMmuExt::Zero64
        };
        let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
            op: if load {
                SoftMmuOp::GprLoadPair
            } else {
                SoftMmuOp::GprStorePair
            },
            size_log2: elem_bytes.trailing_zeros() as u8,
            ext,
            wb_is_pre,
            wb_wrap32: false,
            target0,
            target1,
            wb_target,
            wb_delta,
        });
        self.queue_soft_mmu_cross(SoftMmuCrossStub {
            label: cross_label,
            fault_point,
            resume_point: restore_point,
            resume_label: restore_label,
            desc,
            slow_brk: if load {
                SOFT_MMU_BRK_SLOW_READ
            } else {
                SOFT_MMU_BRK_SLOW_WRITE
            },
            prepare: CrossPrepare::None,
            reload_x16: false,
        });

        self.emit_soft_mmu_translate(
            total_bytes,
            if load {
                SoftMmuAccess::Read
            } else {
                SoftMmuAccess::Write
            },
            Some(cross_label),
            fault_point,
            false,
        );
        self.prepare_soft_mmu_writeback(wb)?;
        let mut targets = [0u8; 2];
        for slot in 0..2 {
            targets[slot] = match registers[slot] {
                Register::Zero => 31,
                register if !protected[slot] => {
                    self.hardware_register(register).expect("direct pair gpr")
                }
                _ if two_protected => {
                    if let Some(borrow) = store_borrow {
                        [17, borrow][slot]
                    } else {
                        // 无原生写回 LDP：Rn=x16 允许与 Rt1=x16 重合。
                        [16, 17][slot]
                    }
                }
                _ => 17,
            };
            if !load && protected[slot] && (slot == 0 || registers[slot] != registers[0]) {
                let source = self.read(Value::Register(registers[slot]), targets[slot])?;
                if source != targets[slot] {
                    let target = targets[slot];
                    dynasm!(self.code; .arch aarch64; mov X(target), X(source));
                }
            }
        }
        self.restore_point(fault_point);
        self.code.push_u32(
            pair_fields(0, PAIR_SIGNED_OFFSET, 16)
                | (opc << 30)
                | (u32::from(load) << 22)
                | (u32::from(targets[1]) << 10)
                | u32::from(targets[0]),
        );
        let mut after = before;
        if let Some(binding) = wb.committed_binding()
            && !(load && (registers[0] == binding.register || registers[1] == binding.register))
        {
            after.push(binding);
        }
        if load {
            for slot in 0..2 {
                if protected[slot] {
                    after.push(Binding {
                        register: registers[slot],
                        location: Location::Hardware(targets[slot]),
                    });
                }
            }
        }
        self.memory_checkpoint(instruction, &after);
        self.commit_soft_mmu_writeback(instruction, wb, &mut after)?;
        if load {
            // 先提交 x17 再提交 x16（按 Double 写回，避免 x16 被覆写）。
            for slot in [1usize, 0usize] {
                if protected[slot] {
                    self.write(registers[slot], targets[slot], Width::Double)?;
                    after.retain(|binding| binding.register != registers[slot]);
                    self.memory_checkpoint(instruction, &after);
                }
            }
        }
        self.code.dynamic_label(restore_label);
        self.restore_point(restore_point);
        let mut restore_after = saved_borrows
            .iter()
            .map(|&(index, location)| Binding {
                register: Register::Gpr(index),
                location,
            })
            .collect::<Vec<_>>();
        for (index, saved) in saved_borrows.into_iter().rev() {
            self.restore_temporary(index, saved);
            restore_after.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &restore_after);
        }
        Ok(())
    }
}
