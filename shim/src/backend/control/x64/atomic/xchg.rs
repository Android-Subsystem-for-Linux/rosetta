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
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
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
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let source_value = self.read(Value::Register(source), 24)?;
        if source_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        self.x64_xchg_aligned(instruction, source, width, preserve)?;
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            let fallback = self.code.new_dynamic_label();
            self.x64_wide_rmw(instruction, width, true, fallback)?;
            dynasm!(self.code; .arch aarch64; b =>finish; =>fallback);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 24, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_xchg_aligned(
        &mut self,
        instruction: &Instruction,
        source: Register,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_swp(width, 24, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 24, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn x64_swp(&mut self, width: Width, source: u8, destination: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (1 << 23)
                | (1 << 22)
                | ((Rmw::Swap as u32) << 12)
                | (u32::from(source) << 16)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }
}
