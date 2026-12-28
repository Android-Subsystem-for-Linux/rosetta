//! BT/BTS/BTR/BTC：寄存器与内存位串，独立 BitTest CF 记录；BT 只读。
use super::*;
use crate::recovery::{X64AtomicKind, X64AtomicOutcome};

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
                let preserve = self.preserve_deferred_layout();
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
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_bit_test_address(address, offset, width, !self.is_soft_mmu(instruction.pc))?;
        dynasm!(self.code; .arch aarch64; mov x23, x16);

        let op = atomic::AtomicOp {
            instruction,
            width,
            locked,
            preserve,
        };
        let atomic_kind = X64AtomicKind::BitTest {
            old: 25,
            offset: 24,
        };
        self.x64_atomic_dispatch(
            op,
            |this| {
                this.x64_bit_test_aligned(op, kind, atomic_kind);
                Ok(())
            },
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    atomic_kind,
                    26,
                    cross_4k,
                    |this| this.x64_bit_test_value(kind, width),
                    |this| {
                        this.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                        Ok(())
                    },
                )
            },
        )
    }

    fn x64_bit_test_aligned(
        &mut self,
        op: atomic::AtomicOp<'_>,
        kind: BitTestKind,
        atomic_kind: X64AtomicKind,
    ) {
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; mov x26, 1; lslv x26, x26, x24);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            let rmw = match kind {
                BitTestKind::Test => unreachable!("read-only x64 bit test"),
                BitTestKind::Set => Rmw::Set,
                BitTestKind::Reset => Rmw::Clear,
                BitTestKind::Complement => Rmw::Xor,
            };
            self.x64_locked_rmw(rmw, op.width, 26, 25, 23);
            self.x64_atomic_completion(
                op.instruction,
                atomic_kind,
                X64AtomicOutcome::Always,
                op.width,
            );
            self.x64_atomic_fence(op.locked);
            self.x64_bit_test_value(kind, op.width);
        } else {
            self.x64_atomic_llsc_loop(
                op,
                atomic_kind,
                26,
                |_| {},
                |this| this.x64_bit_test_value(kind, op.width),
            );
        }
        self.checkpoint(Pc::Guest(op.instruction.next_pc()), 0, false);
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
        address: Address,
        offset: Value,
        width: Width,
        add_window: bool,
    ) -> Result<(), CompileError> {
        let bit_offset = self.read(offset, 24)?;
        if bit_offset != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(bit_offset));
        }
        let base = self.read(address.base, 16)?;
        // 16/32 位地址覆盖须在加上有符号位偏移后再截断；X86 段基址按 32 位回绕，X64 按 64 位叠加。
        let raw = Address {
            address_width: AddressWidth::Bits64,
            segment: None,
            ..address
        };
        self.address(raw, base)?;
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
        match address.address_width {
            AddressWidth::Bits16 => dynasm!(self.code; .arch aarch64; and w16, w16, 0xffff),
            AddressWidth::Bits32 => dynasm!(self.code; .arch aarch64; mov w16, w16),
            AddressWidth::Bits64 => {}
        }
        if let Some(slot) = address.segment {
            let tls = self.read_tls(slot, 17);
            if self.isa == Isa::X86 {
                dynasm!(self.code; .arch aarch64; add w16, W(tls), w16);
            } else {
                dynasm!(self.code; .arch aarch64; add x16, x16, X(tls));
            }
        }
        dynasm!(self.code; .arch aarch64; and x24, x24, u64::from(bits - 1));
        if add_window {
            dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        }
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
        let preserve = self.preserve_deferred_layout();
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
                if self.is_soft_mmu(instruction.pc) {
                    self.x64_bit_test_address(address, offset, width, false)?;
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        25,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    self.x64_bit_test_address(address, offset, width, true)?;
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 25, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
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
