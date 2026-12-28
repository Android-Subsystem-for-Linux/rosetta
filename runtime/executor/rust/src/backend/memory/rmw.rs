//! 原生标量 RMW 保留一次原子提交，普通数据寄存器直接驻留。
use super::{Access, CompileError, Compiler, SoftMmuAccess};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(in crate::backend) fn atomic_rmw(
        &mut self,
        instruction: &Instruction,
        kind: Rmw,
        source: Register,
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 scalar RMW"));
        }
        if self.is_soft_mmu(instruction.pc) {
            return self.atomic_rmw_soft_mmu(
                instruction,
                kind,
                source,
                destination,
                base,
                width,
                acquire,
                release,
            );
        }
        let result = match destination {
            Register::Gpr(index) if index < 31 && !Self::reserved(index) => index,
            Register::Gpr(index) if index < 31 => 17,
            Register::Zero => 31,
            _ => return Err(CompileError::Register),
        };
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        let data = self.read(Value::Register(source), 17)?;
        // Window projection replaces native Rn. If guest Rt is also Rn, a Data
        // Abort must recover that input from the unchanged projected address.
        let before = if destination == base && result != 17 && result != 31 {
            self.layout(Layout {
                bindings: vec![Binding {
                    register: destination,
                    location: Location::GuestAddress(16),
                }],
                ..Layout::default()
            })
        } else {
            0
        };
        self.checkpoint(Pc::Guest(instruction.pc), before, true);
        self.emit_ldop(kind, width, acquire, release, data, rn as u8, result);
        let bindings = if result == 17 {
            vec![Binding {
                register: destination,
                location: Location::Hardware(result),
            }]
        } else {
            Vec::new()
        };
        self.memory_checkpoint(instruction, &bindings);
        if result == 17 {
            self.write(destination, result, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn atomic_rmw_soft_mmu(
        &mut self,
        instruction: &Instruction,
        kind: Rmw,
        source: Register,
        destination: Register,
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
        // Soft-MMU 模式下 x16 为 host_va（禁用 Location::GuestAddress(16)）：
        // 若 destination == base，则经 x17 中转，故障时基址原值仍在寄存器中。
        let direct = match destination {
            Register::Gpr(index) if index < 31 && !Self::reserved(index) && destination != base => {
                Some(index)
            }
            Register::Zero => Some(31),
            Register::Gpr(index) if index < 31 => None,
            _ => return Err(CompileError::Register),
        };
        let result = direct.unwrap_or(17);
        let source_direct = match source {
            Register::Zero => Some(31),
            Register::Gpr(index) if index < 31 && !Self::reserved(index) => Some(index),
            Register::Gpr(index) if index < 31 => None,
            _ => return Err(CompileError::Register),
        };
        let mut before = Vec::new();
        let mut temporary = None;
        let data_reg = if let Some(hw) = source_direct {
            hw
        } else if result != 17 {
            17
        } else {
            let avoid = [source, destination, base]
                .into_iter()
                .fold(0u32, |mask, reg| match reg {
                    Register::Gpr(index) => mask | (1 << index),
                    _ => mask,
                });
            let temps = self.borrow_a64_cross_temps(instruction, avoid, 1)?;
            let (index, saved) = temps[0];
            before.push(Binding {
                register: Register::Gpr(index),
                location: saved,
            });
            temporary = Some((index, saved));
            index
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
        let cross_label = (bytes > 1).then(|| self.code.new_dynamic_label());
        let done_label = (bytes > 1).then(|| self.code.new_dynamic_label());

        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Write, cross_label, fault_point, false);
        let data = if source_direct.is_some() {
            data_reg
        } else {
            self.read(Value::Register(source), data_reg)?
        };
        self.restore_point(fault_point);
        self.emit_ldop(kind, width, acquire, release, data, 16, result);
        let mut after = before;
        if direct.is_none() {
            after.push(Binding {
                register: destination,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &after);
        if direct.is_none() {
            self.write(destination, result, width)?;
            after.retain(|binding| binding.register != destination);
            self.memory_checkpoint(instruction, &after);
        }
        if let Some((index, saved)) = temporary {
            self.restore_temporary(index, saved);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);

        if let (Some(cross), Some(done)) = (cross_label, done_label) {
            dynasm!(self.code; .arch aarch64; b =>done; =>cross);
            self.restore_point(self.make_point(Pc::Guest(instruction.pc), before_layout, false));
            if let Some((index, saved)) = temporary {
                self.restore_temporary(index, saved);
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            self.atomic_rmw_cross_atomic(
                instruction,
                kind,
                source,
                destination,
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

    fn atomic_rmw_cross_atomic(
        &mut self,
        instruction: &Instruction,
        kind: Rmw,
        source: Register,
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        self.a64_atomic_begin_exclusive(instruction, 0)?;
        let avoid = [source, destination, base]
            .into_iter()
            .fold(0u32, |mask, reg| match reg {
                Register::Gpr(index) => mask | (1 << index),
                _ => mask,
            });
        let temps = self.borrow_a64_cross_temps(instruction, avoid, 3)?;
        let [ea_tmp, old_tmp, new_tmp] = [temps[0].0, temps[1].0, temps[2].0];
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
        let src_hw = self.read(Value::Register(source), 17)?;
        let wide = width == Width::Double;
        match kind {
            Rmw::Add => {
                if wide {
                    dynasm!(self.code; .arch aarch64; add X(new_tmp), X(old_tmp), X(src_hw));
                } else {
                    dynasm!(self.code; .arch aarch64; add W(new_tmp), W(old_tmp), W(src_hw));
                }
            }
            Rmw::Clear => {
                if wide {
                    dynasm!(self.code; .arch aarch64; bic X(new_tmp), X(old_tmp), X(src_hw));
                } else {
                    dynasm!(self.code; .arch aarch64; bic W(new_tmp), W(old_tmp), W(src_hw));
                }
            }
            Rmw::Xor => {
                if wide {
                    dynasm!(self.code; .arch aarch64; eor X(new_tmp), X(old_tmp), X(src_hw));
                } else {
                    dynasm!(self.code; .arch aarch64; eor W(new_tmp), W(old_tmp), W(src_hw));
                }
            }
            Rmw::Set => {
                if wide {
                    dynasm!(self.code; .arch aarch64; orr X(new_tmp), X(old_tmp), X(src_hw));
                } else {
                    dynasm!(self.code; .arch aarch64; orr W(new_tmp), W(old_tmp), W(src_hw));
                }
            }
            Rmw::Swap => {
                if wide {
                    dynasm!(self.code; .arch aarch64; mov X(new_tmp), X(src_hw));
                } else {
                    dynasm!(self.code; .arch aarch64; mov W(new_tmp), W(src_hw));
                }
            }
            Rmw::SignedMax | Rmw::SignedMin | Rmw::UnsignedMax | Rmw::UnsignedMin => {
                let signed = matches!(kind, Rmw::SignedMax | Rmw::SignedMin);
                let max = matches!(kind, Rmw::SignedMax | Rmw::UnsignedMax);
                // 统一扩展到 64 位后用纯位运算判 `a < b`，避免改写 guest NZCV。
                match (width, signed) {
                    (Width::Double, _) => {
                        dynasm!(self.code; .arch aarch64; mov x16, X(old_tmp); mov x17, X(src_hw));
                    }
                    (Width::Word, true) => {
                        dynasm!(self.code; .arch aarch64; sxtw x16, W(old_tmp); sxtw x17, W(src_hw));
                    }
                    (Width::Word, false) => {
                        dynasm!(self.code; .arch aarch64; mov w16, W(old_tmp); mov w17, W(src_hw));
                    }
                    (Width::Half, true) => {
                        dynasm!(self.code; .arch aarch64; sxth x16, W(old_tmp); sxth x17, W(src_hw));
                    }
                    (Width::Half, false) => {
                        dynasm!(self.code; .arch aarch64; uxth w16, W(old_tmp); uxth w17, W(src_hw));
                    }
                    (Width::Byte, true) => {
                        dynasm!(self.code; .arch aarch64; sxtb x16, W(old_tmp); sxtb x17, W(src_hw));
                    }
                    (Width::Byte, false) => {
                        dynasm!(self.code; .arch aarch64; uxtb w16, W(old_tmp); uxtb w17, W(src_hw));
                    }
                }
                // `old < src` 的 bit 63：符号位不同时有符号取 `old & !src`、无符号取 `!old & src`；
                // 符号位相同时取 `~(old ^ src) & (old - src)`。
                let pick_src = self.code.new_dynamic_label();
                let done_cmp = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64;
                    sub X(new_tmp), x16, x17;
                    eor x16, x16, x17;
                    bic X(new_tmp), X(new_tmp), x16
                );
                if signed {
                    // `old & !src`: 此时 x16 = old ^ src, x17 = src => old = x16 ^ x17 => old & !src = x16 & !x17.
                    dynasm!(self.code; .arch aarch64; bic x16, x16, x17; orr X(new_tmp), X(new_tmp), x16);
                } else {
                    // `!old & src`: 此时 x16 = old ^ src, x17 = src => !old & src = x16 & x17.
                    dynasm!(self.code; .arch aarch64; and x16, x16, x17; orr X(new_tmp), X(new_tmp), x16);
                }
                // new_tmp bit 63 == 1 当且仅当 old < src。max 时 old < src 选 src；min 时 old >= src 选 src。
                if max {
                    dynasm!(self.code; .arch aarch64; tbnz X(new_tmp), 63, =>pick_src);
                } else {
                    dynasm!(self.code; .arch aarch64; tbz X(new_tmp), 63, =>pick_src);
                }
                dynasm!(self.code; .arch aarch64;
                    mov X(new_tmp), X(old_tmp);
                    b =>done_cmp;
                    =>pick_src;
                    mov X(new_tmp), x17;
                    =>done_cmp
                );
            }
        }
        if release {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        let mut after_bindings = borrow_bindings;
        if destination != Register::Zero {
            after_bindings.push(Binding {
                register: destination,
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
            new_tmp,
            borrow_layout,
            Pc::Guest(instruction.next_pc()),
            after_layout,
        );
        if acquire {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        if destination != Register::Zero {
            self.write(destination, old_tmp, width)?;
            after_bindings.retain(|binding| binding.register != destination);
            self.memory_checkpoint(instruction, &after_bindings);
        }
        for (index, saved) in temps.into_iter().rev() {
            self.restore_temporary(index, saved);
            after_bindings.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &after_bindings);
        }
        Ok(())
    }
}
