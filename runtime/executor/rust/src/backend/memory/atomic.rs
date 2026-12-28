//! 原生 LSE CAS；只展开地址和受保护操作数，不拆分原子提交。
use super::{Access, CompileError, Compiler, SoftMmuAccess};
use crate::{
    backend::aliases::Place,
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    fn atomic_size(width: Width) -> u32 {
        width.bits().trailing_zeros() - 3
    }

    pub(in crate::backend) fn emit_ldxr(
        &mut self,
        width: Width,
        acquire: bool,
        base: u8,
        destination: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x085f_7c00
                | (size << 30)
                | (u32::from(acquire) << 15)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    pub(in crate::backend) fn emit_stxr(
        &mut self,
        width: Width,
        release: bool,
        status: u8,
        base: u8,
        data: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x0800_7c00
                | (size << 30)
                | (u32::from(release) << 15)
                | (u32::from(status) << 16)
                | (u32::from(base) << 5)
                | u32::from(data),
        );
    }

    pub(in crate::backend) fn emit_ldxp(
        &mut self,
        width: Width,
        acquire: bool,
        base: u8,
        first: u8,
        second: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x087f_0000
                | (size << 30)
                | (u32::from(acquire) << 15)
                | (u32::from(second) << 10)
                | (u32::from(base) << 5)
                | u32::from(first),
        );
    }

    pub(in crate::backend) fn emit_stxp(
        &mut self,
        width: Width,
        release: bool,
        status: u8,
        base: u8,
        first: u8,
        second: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x0820_0000
                | (size << 30)
                | (u32::from(status) << 16)
                | (u32::from(release) << 15)
                | (u32::from(second) << 10)
                | (u32::from(base) << 5)
                | u32::from(first),
        );
    }

    pub(in crate::backend) fn emit_cas(
        &mut self,
        width: Width,
        acquire: bool,
        release: bool,
        expected: u8,
        base: u8,
        desired: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x08a0_7c00
                | (size << 30)
                | (u32::from(acquire) << 22)
                | (u32::from(expected) << 16)
                | (u32::from(release) << 15)
                | (u32::from(base) << 5)
                | u32::from(desired),
        );
    }

    pub(in crate::backend) fn emit_ldop(
        &mut self,
        kind: Rmw,
        width: Width,
        acquire: bool,
        release: bool,
        source: u8,
        base: u8,
        destination: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (u32::from(acquire) << 23)
                | (u32::from(release) << 22)
                | (u32::from(source) << 16)
                | ((kind as u32) << 12)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    pub(in crate::backend) fn compare_swap(
        &mut self,
        instruction: &Instruction,
        expected: Register,
        desired: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 compare and swap"));
        }
        if self.is_soft_mmu(instruction.pc) {
            return self.compare_swap_soft_mmu(
                instruction,
                expected,
                desired,
                base,
                width,
                acquire,
                release,
            );
        }
        let direct = self.atomic_register(expected)?;
        let result = direct.unwrap_or(17);
        let data = self.atomic_register(desired)?;
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;

        let mut bindings = Vec::new();
        let mut temporary = None;
        let data = if desired == expected {
            result
        } else if let Some(data) = data {
            data
        } else {
            let scratch = if result != 17 {
                17
            } else {
                let index = (0..31u8)
                    .find(|index| {
                        !Self::reserved(*index)
                            && ![expected, desired, base].contains(&Register::Gpr(*index))
                            && !self.aliases.occupied(*index)
                    })
                    .ok_or(CompileError::Register)?;
                let saved = self.preserve_temporary(index, 0)?;
                bindings.push(Binding {
                    register: Register::Gpr(index),
                    location: saved,
                });
                let layout = self.layout(Layout {
                    bindings: bindings.clone(),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                temporary = Some((index, saved));
                index
            };
            self.read(Value::Register(desired), scratch)?
        };
        if direct.is_none() {
            self.read(Value::Register(expected), result)?;
        }
        let before = self.layout(Layout {
            bindings: bindings.clone(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), before, true);
        // Rs/Rt=31 保留原生 ZR 编码，A/R 也保留；不在软件中重解释 acquire。
        self.emit_cas(width, acquire, release, result, rn as u8, data);
        if direct.is_none() {
            bindings.push(Binding {
                register: expected,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &bindings);
        if direct.is_none() {
            self.write(expected, result, width)?;
            bindings.retain(|binding| binding.register != expected);
            self.memory_checkpoint(instruction, &bindings);
        }
        if let Some((index, saved)) = temporary {
            self.restore_temporary(index, saved);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn atomic_register(&self, register: Register) -> Result<Option<u8>, CompileError> {
        match register {
            Register::Zero => Ok(Some(31)),
            Register::Gpr(index) if index < 31 => Ok(match self.aliased(register) {
                Some(Place::Gpr(index)) => Some(index),
                Some(Place::Lane { .. }) => None,
                None => (!Self::reserved(index)).then_some(index),
            }),
            _ => Err(CompileError::Register),
        }
    }

    fn compare_swap_soft_mmu(
        &mut self,
        instruction: &Instruction,
        expected: Register,
        desired: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        let bytes = width.bits() / 8;
        let base_hw = self.memory_base(Value::Register(base), instruction, Access::Read)?;
        if base_hw != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(base_hw));
        }

        // 若 expected == base，通过 x17 中转避免故障时改写基址输入（不使用 GuestAddress(16)）。
        let direct = self.atomic_register(expected)?.filter(|_| expected != base);
        let result = direct.unwrap_or(17);
        let data_direct = self.atomic_register(desired)?;

        let mut bindings = Vec::new();
        let mut temporary = None;
        let data_target = if desired == expected {
            Some(result)
        } else if let Some(hw) = data_direct {
            Some(hw)
        } else if result != 17 {
            Some(17)
        } else {
            let index = (0..31u8)
                .find(|index| {
                    !Self::reserved(*index)
                        && ![expected, desired, base].contains(&Register::Gpr(*index))
                        && !self.aliases.occupied(*index)
                })
                .ok_or(CompileError::Register)?;
            let saved = self.preserve_temporary(index, 0)?;
            bindings.push(Binding {
                register: Register::Gpr(index),
                location: saved,
            });
            let layout = self.layout(Layout {
                bindings: bindings.clone(),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            temporary = Some((index, saved));
            Some(index)
        };
        let before = if bindings.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: bindings.clone(),
                ..Layout::default()
            })
        };
        let fault_point = self.make_point(Pc::Guest(instruction.pc), before, true);
        let cross_label = (bytes > 1).then(|| self.code.new_dynamic_label());
        let done_label = (bytes > 1).then(|| self.code.new_dynamic_label());

        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Write, cross_label, fault_point, false);

        // Soft-MMU 转换完成后再装载 desired/expected，避免被 x17 踩踏。
        let data = match data_target {
            Some(target) if desired == expected => target,
            Some(target) if data_direct.is_some() => target,
            Some(scratch) => self.read(Value::Register(desired), scratch)?,
            None => unreachable!(),
        };
        if direct.is_none() {
            self.read(Value::Register(expected), result)?;
        }
        self.restore_point(fault_point);
        self.emit_cas(width, acquire, release, result, 16, data);
        let mut after = bindings.clone();
        if direct.is_none() {
            after.push(Binding {
                register: expected,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &after);
        if direct.is_none() {
            self.write(expected, result, width)?;
            after.retain(|binding| binding.register != expected);
            self.memory_checkpoint(instruction, &after);
        }
        if let Some((index, saved)) = temporary {
            self.restore_temporary(index, saved);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);

        if let (Some(cross), Some(done)) = (cross_label, done_label) {
            dynasm!(self.code; .arch aarch64; b =>done; =>cross);
            self.restore_point(self.make_point(Pc::Guest(instruction.pc), before, false));
            if let Some((index, saved)) = temporary {
                self.restore_temporary(index, saved);
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            self.compare_swap_cross_atomic(
                instruction,
                expected,
                desired,
                base,
                width,
                acquire,
                release,
            )?;
            self.code.dynamic_label(done);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn compare_swap_cross_atomic(
        &mut self,
        instruction: &Instruction,
        expected: Register,
        desired: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        self.a64_atomic_begin_exclusive(instruction, 0)?;
        let avoid = [expected, desired, base]
            .into_iter()
            .fold(0u32, |mask, reg| match reg {
                Register::Gpr(index) => mask | (1 << index),
                _ => mask,
            });
        let temps = self.borrow_a64_cross_temps(instruction, avoid, 3)?;
        let [ea_tmp, old_tmp, val_tmp] = [temps[0].0, temps[1].0, temps[2].0];
        let borrow_bindings: Vec<Binding> = temps
            .iter()
            .map(|&(index, location)| Binding {
                register: Register::Gpr(index),
                location,
            })
            .collect();
        let borrow_layout = self.layout(Layout {
            bindings: borrow_bindings.clone(),
            ..Layout::default()
        });
        let base_hw = self.read(Value::Register(base), 16)?;
        dynasm!(self.code; .arch aarch64; mov X(ea_tmp), X(base_hw); mov x16, X(ea_tmp));
        self.x64_soft_mmu_load_ea(
            instruction,
            width,
            old_tmp,
            borrow_layout,
            Pc::Guest(instruction.pc),
            borrow_layout,
        );
        let exp_hw = self.read(Value::Register(expected), 16)?;
        let des_hw = self.read(Value::Register(desired), 17)?;
        // 按 width 截断比较（用 eor+cbnz 避免改写 guest NZCV）；不等时写回旧值以保留无条件写权限检查。
        let not_eq = self.code.new_dynamic_label();
        let cmp_done = self.code.new_dynamic_label();
        match width {
            Width::Double => dynasm!(self.code; .arch aarch64;
                eor x16, X(old_tmp), X(exp_hw);
                cbnz x16, =>not_eq;
                mov X(val_tmp), X(des_hw);
                b =>cmp_done;
                =>not_eq;
                mov X(val_tmp), X(old_tmp);
                =>cmp_done
            ),
            Width::Word => dynasm!(self.code; .arch aarch64;
                eor w16, W(old_tmp), W(exp_hw);
                cbnz w16, =>not_eq;
                mov W(val_tmp), W(des_hw);
                b =>cmp_done;
                =>not_eq;
                mov W(val_tmp), W(old_tmp);
                =>cmp_done
            ),
            Width::Half => dynasm!(self.code; .arch aarch64;
                eor w16, W(old_tmp), W(exp_hw);
                and w16, w16, 0xffff;
                cbnz w16, =>not_eq;
                mov W(val_tmp), W(des_hw);
                b =>cmp_done;
                =>not_eq;
                mov W(val_tmp), W(old_tmp);
                =>cmp_done
            ),
            Width::Byte => dynasm!(self.code; .arch aarch64;
                eor w16, W(old_tmp), W(exp_hw);
                and w16, w16, 0xff;
                cbnz w16, =>not_eq;
                mov W(val_tmp), W(des_hw);
                b =>cmp_done;
                =>not_eq;
                mov W(val_tmp), W(old_tmp);
                =>cmp_done
            ),
        }
        if release {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        let mut after_bindings = borrow_bindings;
        if expected != Register::Zero {
            after_bindings.push(Binding {
                register: expected,
                location: Location::Hardware(old_tmp),
            });
        }
        let after_layout = self.layout(Layout {
            bindings: after_bindings.clone(),
            ..Layout::default()
        });
        dynasm!(self.code; .arch aarch64; mov x16, X(ea_tmp));
        self.x64_soft_mmu_store_ea(
            instruction,
            width,
            val_tmp,
            borrow_layout,
            Pc::Guest(instruction.next_pc()),
            after_layout,
        );
        if acquire {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        if expected != Register::Zero {
            self.write(expected, old_tmp, width)?;
            after_bindings.retain(|binding| binding.register != expected);
            self.memory_checkpoint(instruction, &after_bindings);
        }
        for (index, saved) in temps.into_iter().rev() {
            self.restore_temporary(index, saved);
            after_bindings.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &after_bindings);
        }
        Ok(())
    }

    pub(super) fn borrow_a64_cross_temps(
        &mut self,
        instruction: &Instruction,
        mut avoid: u32,
        count: usize,
    ) -> Result<Vec<(u8, Location)>, CompileError> {
        let mut saved = Vec::with_capacity(count);
        let mut bindings = Vec::with_capacity(count);
        for lane in 0..count {
            let index = (0..31u8)
                .find(|i| {
                    !Self::reserved(*i) && avoid & (1 << i) == 0 && !self.aliases.occupied(*i)
                })
                .ok_or(CompileError::Register)?;
            avoid |= 1 << index;
            let loc = self.preserve_temporary(index, lane as u8)?;
            saved.push((index, loc));
            bindings.push(Binding {
                register: Register::Gpr(index),
                location: loc,
            });
            let layout = self.layout(Layout {
                bindings: bindings.clone(),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        }
        Ok(saved)
    }
}
