//! XCHG 的寄存器交换与隐含锁内存交换。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_xchg(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let preserve = self.preserve_deferred_layout();
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let old_destination = self.read(Value::Register(destination), 25)?;
                if old_destination != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old_destination));
                }
                let old_source = self.read(Value::Register(source), 24)?;
                if old_source != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(old_source));
                }
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x25, x25, mask; and x24, x24, mask);
                }
                let (destination_index, destination_shift) = Self::x64_register_parts(destination)?;
                let (source_index, source_shift) = Self::x64_register_parts(source)?;
                let bindings = if destination_index == source_index {
                    let original = self.read(Value::Register(Register::Gpr(source_index)), 23)?;
                    if original != 23 {
                        dynasm!(self.code; .arch aarch64; mov x23, X(original));
                    }
                    self.x64_atomic_insert(23, 25, width, source_shift);
                    self.x64_atomic_insert(23, 24, width, destination_shift);
                    vec![Binding {
                        register: Register::Gpr(source_index),
                        location: Location::Hardware(23),
                    }]
                } else {
                    vec![
                        Self::x64_result_binding(source, 25, width)?,
                        Self::x64_result_binding(destination, 24, width)?,
                    ]
                };
                self.memory_checkpoint(instruction, &bindings);
                self.write(source, 25, width)?;
                self.write(destination, 24, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            Operand::Memory(address) => self.x64_xchg_memory(instruction, address, source, width),
            _ => Err(CompileError::Register),
        }
    }

    fn x64_xchg_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        source: Register,
        width: Width,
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
            locked: true,
            preserve,
        };
        let kind = X64AtomicKind::Xchg { source, old: 25 };
        self.x64_atomic_dispatch(
            op,
            |this| this.x64_xchg_aligned(op, source, kind),
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    kind,
                    24,
                    cross_4k,
                    |_| {},
                    |this| {
                        this.write(source, 25, width)?;
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_xchg_aligned(
        &mut self,
        op: AtomicOp<'_>,
        source: Register,
        kind: X64AtomicKind,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            self.x64_locked_rmw(Rmw::Swap, op.width, 24, 25, 23);
            self.x64_atomic_completion(op.instruction, kind, X64AtomicOutcome::Always, op.width);
            self.x64_atomic_fence(true);
        } else {
            self.x64_atomic_llsc_loop(op, kind, 24, |_| {}, |_| {});
        }
        self.write(source, 25, op.width)?;
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
        Ok(())
    }
}
