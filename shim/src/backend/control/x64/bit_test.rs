//! BT/BTS/BTR/BTC：寄存器与内存位串，独立 BitTest CF 记录；BT 只读。
use super::*;
use crate::recovery::{X64AtomicKind, X64AtomicOutcome};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_bit_test(
        &mut self,
        instruction: &Instruction,
        kind: BitTestKind,
        destination: Operand,
        offset: Value,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 bit test has no byte form"));
        }
        if kind == BitTestKind::Test {
            return self.x64_bit_test_read(instruction, destination, offset, width);
        }
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let old = self.read(Value::Register(destination), 25)?;
                if old != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old));
                }
                self.x64_bit_test_offset(offset, width)?;
                self.x64_bit_test_value(kind, width);
                let bindings = [Self::x64_result_binding(destination, 26, width)?];
                self.memory_checkpoint(instruction, &bindings);
                self.write(destination, 26, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            Operand::Memory(address) => {
                self.x64_bit_test_memory(instruction, kind, address, offset, width, locked)
            }
            _ => Err(CompileError::Register),
        }
    }

    fn x64_bit_test_memory(
        &mut self,
        instruction: &Instruction,
        kind: BitTestKind,
        address: Address,
        offset: Value,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_bit_test_address(instruction, address, offset, width)?;
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(locked);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        let mask = u64::from(width.bits() / 8 - 1);
        dynasm!(self.code; .arch aarch64; and x17, x23, mask);
        self.zero_condition(17, true, true, unaligned);
        self.x64_bit_test_aligned(instruction, kind, width, locked, preserve)?;
        dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let fallback = self.code.new_dynamic_label();
        self.x64_wide_rmw(instruction, width, locked, fallback)?;
        dynasm!(self.code; .arch aarch64; b =>finish; =>fallback);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_reader_exit();
        self.x64_atomic_writer_enter(instruction, preserve);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        self.x64_atomic_read(instruction, width, preserve, 25)?;
        self.x64_bit_test_value(kind, width);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_atomic_store(width, 26, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::BitTest {
                old: 25,
                offset: 24,
            },
            X64AtomicOutcome::Always,
            width,
        );
        self.x64_atomic_fence(locked);
        self.x64_atomic_writer_exit();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(finish);
        Ok(())
    }

    fn x64_bit_test_aligned(
        &mut self,
        instruction: &Instruction,
        kind: BitTestKind,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; mov x26, 1; lslv x26, x26, x24);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            let rmw = match kind {
                BitTestKind::Test => unreachable!("read-only x64 bit test"),
                BitTestKind::Set => Rmw::Set,
                BitTestKind::Reset => Rmw::Clear,
                BitTestKind::Complement => Rmw::Xor,
            };
            self.x64_locked_rmw(rmw, width, 26, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::BitTest {
                    old: 25,
                    offset: 24,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(locked);
            self.x64_bit_test_value(kind, width);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_bit_test_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::BitTest {
                    old: 25,
                    offset: 24,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(locked);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::BitTest {
                    old: 25,
                    offset: 24,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn x64_bit_test_offset(&mut self, offset: Value, width: Width) -> Result<(), CompileError> {
        let offset = self.read(offset, 24)?;
        if offset != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(offset));
        }
        dynasm!(self.code; .arch aarch64; and x24, x24, u64::from(width.bits() - 1));
        Ok(())
    }

    fn x64_bit_test_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        offset: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let bit_offset = self.read(offset, 24)?;
        if bit_offset != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(bit_offset));
        }
        let base = self.read(address.base, 16)?;
        self.address(address, base)?;
        let bits = u32::from(width.bits());
        // 立即数高位被忽略；只有寄存器偏移会按有符号单元数扩展内存位串。
        if !matches!(offset, Value::Immediate(_)) {
            match width {
                Width::Half => dynasm!(self.code; .arch aarch64; sxth x17, w24),
                Width::Word => dynasm!(self.code; .arch aarch64; sxtw x17, w24),
                Width::Double => dynasm!(self.code; .arch aarch64; mov x17, x24),
                Width::Byte => unreachable!("rejected x64 bit test width"),
            }
            let bytes = u32::from(width.bits() / 8);
            dynasm!(self.code; .arch aarch64;
                asr x17, x17, bits.trailing_zeros();
                lsl x17, x17, bytes.trailing_zeros();
                add x16, x16, x17
            );
        }
        dynasm!(self.code; .arch aarch64; and x24, x24, u64::from(bits - 1));
        let fault = if address.segment.is_none()
            && matches!(address.base, Value::Register(Register::Gpr(4 | 5)))
        {
            ExitKind::X64StackFault
        } else {
            ExitKind::X64GeneralProtection
        };
        self.x64_memory_range(instruction, fault, width.bits() / 8);
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(())
    }

    fn x64_bit_test_value(&mut self, kind: BitTestKind, width: Width) {
        dynasm!(self.code; .arch aarch64;
            lsr x17, x25, x24;
            and x17, x17, 1;
            mov x26, 1;
            lslv x26, x26, x24
        );
        match kind {
            BitTestKind::Test => unreachable!("read-only x64 bit test"),
            BitTestKind::Set => dynasm!(self.code; .arch aarch64; orr x26, x25, x26),
            BitTestKind::Reset => {
                dynasm!(self.code; .arch aarch64; mvn x26, x26; and x26, x25, x26)
            }
            BitTestKind::Complement => dynasm!(self.code; .arch aarch64; eor x26, x25, x26),
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x26, x26, mask);
        }
        self.x64_bit_test_patch();
    }

    fn x64_bit_test_read(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        offset: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let old = self.read(Value::Register(destination), 25)?;
                if old != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old));
                }
                self.x64_bit_test_offset(offset, width)?;
            }
            Operand::Memory(address) => {
                self.x64_bit_test_address(instruction, address, offset, width)?;
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w25, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w25, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x25, [x16]),
                    Width::Byte => unreachable!("rejected x64 bit test width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            _ => return Err(CompileError::Register),
        }
        dynasm!(self.code; .arch aarch64; lsr x17, x25, x24; and x17, x17, 1);
        self.x64_bit_test_patch();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend::control::x64) fn x64_bit_test_patch(&mut self) {
        // x19–x21 保留入口记录；bit12 标记 BitTest，bit13 保存新 CF。
        self.constant(16, 0x1000);
        dynasm!(self.code; .arch aarch64;
            bfi x22, xzr, 13, 1;
            lsl x17, x17, 13;
            orr x22, x22, x16;
            orr x22, x22, x17
        );
        self.known_flags = None;
    }
}
