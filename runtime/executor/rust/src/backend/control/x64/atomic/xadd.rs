//! XADD 的寄存器交换加法与内存提交。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_xadd(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let preserve = self.preserve_deferred_layout();
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let old = self.read(Value::Register(destination), 25)?;
                if old != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old));
                }
                let source_value = self.read(Value::Register(source), 24)?;
                if source_value != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
                }
                self.x64_atomic_add_value(width);
                let (destination_index, destination_shift) = Self::x64_register_parts(destination)?;
                let (source_index, source_shift) = Self::x64_register_parts(source)?;
                let bindings = if destination_index == source_index {
                    let original = self.read(Value::Register(Register::Gpr(source_index)), 23)?;
                    if original != 23 {
                        dynasm!(self.code; .arch aarch64; mov x23, X(original));
                    }
                    self.x64_atomic_insert(23, 25, width, source_shift);
                    self.x64_atomic_insert(23, 21, width, destination_shift);
                    vec![Binding {
                        register: Register::Gpr(source_index),
                        location: Location::Hardware(23),
                    }]
                } else {
                    vec![
                        Self::x64_result_binding(source, 25, width)?,
                        Self::x64_result_binding(destination, 21, width)?,
                    ]
                };
                // 纯整数操作可以在任一写回前完成；绑定覆盖所有部分写入状态。
                self.memory_checkpoint(instruction, &bindings);
                self.write(source, 25, width)?;
                self.write(destination, 21, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            Operand::Memory(address) => {
                self.x64_xadd_memory(instruction, address, source, width, locked)
            }
            _ => Err(CompileError::Register),
        }
    }

    fn x64_xadd_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        source: Register,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let source_value = self.read(Value::Register(source), 24)?;
        if source_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
        }
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);

        let op = AtomicOp {
            instruction,
            width,
            locked,
            preserve,
        };
        let kind = X64AtomicKind::Xadd { source, old: 25 };
        self.x64_atomic_dispatch(
            op,
            |this| this.x64_xadd_aligned(op, source, kind),
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    kind,
                    26,
                    cross_4k,
                    |this| this.x64_atomic_add_value(width),
                    |this| {
                        this.write(source, 25, width)?;
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_xadd_aligned(
        &mut self,
        op: AtomicOp<'_>,
        source: Register,
        kind: X64AtomicKind,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            self.x64_atomic_cas_loop(
                op,
                kind,
                |this| this.x64_atomic_add_value(op.width),
                |this| this.write(source, 25, op.width),
            )?;
        } else {
            self.x64_atomic_llsc_loop(
                op,
                kind,
                26,
                |_| {},
                |this| this.x64_atomic_add_value(op.width),
            );
            self.write(source, 25, op.width)?;
        }
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_atomic_add_value(&mut self, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64;
                and x19, x19, mask;
                and x20, x20, mask;
                and x25, x25, mask
            );
        }
        dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x26, x25, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        self.deferred_tag(Binary::Add.flag_tag(width));
        self.known_flags = None;
    }
}
