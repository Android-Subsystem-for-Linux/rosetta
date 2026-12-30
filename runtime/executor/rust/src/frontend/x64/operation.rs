//! x64 操作码到共享 IR 的穷举分派表；向量分派归属 `vector` 子模块。
mod vector;

use super::*;

impl X64 {
    pub(super) fn operation(&self) -> Result<Operation, DecodeError> {
        if self.mmx_present() {
            return self.mmx_operation();
        }
        if let Some(result) = self.vector_dispatch() {
            return result;
        }
        if let Some(result) = self.x87_dispatch() {
            return result;
        }
        Ok(match self.vector.opcode {
            // `F3 90` 是 PAUSE：自旋等待提示，映射为 A64 的 YIELD。
            Opcode::NOP if self.pause => Operation::Pause,
            Opcode::NOP | Opcode::ENDBR64 | Opcode::ENDBR32 | Opcode::FNOP => Operation::Nop,
            Opcode::PREFETCHNTA
            | Opcode::PREFETCH0
            | Opcode::PREFETCH1
            | Opcode::PREFETCH2
            | Opcode::PREFETCHW => {
                if self.instruction.operand(0).is_memory() {
                    Operation::Prefetch {
                        address: self.address(0, true)?,
                        hint: match self.vector.opcode {
                            Opcode::PREFETCHNTA => 3,
                            Opcode::PREFETCH0 => 0,
                            Opcode::PREFETCH1 => 2,
                            Opcode::PREFETCHW => 16,
                            _ => 4,
                        },
                    }
                } else {
                    Operation::Nop
                }
            }
            Opcode::CLFLUSH | Opcode::CLFLUSHOPT => {
                if !self.instruction.operand(0).is_memory() {
                    return Err(DecodeError::Invalid {
                        isa: self.isa,
                        pc: self.pc,
                    });
                }
                Operation::X64Clflush {
                    address: self.address(0, true)?,
                }
            }
            Opcode::MOVNTI => {
                if !self.instruction.operand(0).is_memory() {
                    return Err(DecodeError::Invalid {
                        isa: self.isa,
                        pc: self.pc,
                    });
                }
                let width = self.width(1)?;
                if !matches!(width, Width::Word | Width::Double)
                    || (self.isa == Isa::X86 && width == Width::Double)
                {
                    return Err(self.unsupported());
                }
                Operation::Store {
                    source: self.value(1)?,
                    address: MemoryAddress::Offset(self.address(0, true)?),
                    width,
                    ordering: Ordering::Plain,
                }
            }
            // Guest ring 3 has no port I/O permission. Fault before modifying registers.
            Opcode::HLT | Opcode::IN => Operation::Exit {
                kind: ExitKind::X64GeneralProtection,
                target: Value::Immediate(self.pc),
                condition: None,
            },
            Opcode::INT => {
                let Value::Immediate(vector) = self.value(0)? else {
                    return Err(self.unsupported());
                };
                Operation::Exit {
                    kind: if self.int3 {
                        ExitKind::X64Breakpoint
                    } else {
                        ExitKind::X64Interrupt {
                            vector: vector as u8,
                            length: self.length,
                        }
                    },
                    target: Value::Immediate(if self.int3 { self.next_pc() } else { self.pc }),
                    condition: None,
                }
            }
            // 与 Box64 相同取系统域：LFENCE→DMB LD、MFENCE→DMB SY、SFENCE→DMB ST。
            Opcode::LFENCE => Operation::Barrier {
                kind: BarrierOp::Dmb,
                option: 0b1101,
            },
            Opcode::MFENCE => Operation::Barrier {
                kind: BarrierOp::Dmb,
                option: 0b1111,
            },
            Opcode::SFENCE => Operation::Barrier {
                kind: BarrierOp::Dmb,
                option: 0b1110,
            },
            Opcode::RDTSC => Operation::X64Rdtsc,
            Opcode::RDTSCP => Operation::X64Rdtscp,
            Opcode::CPUID => Operation::X64Cpuid,
            Opcode::FXSAVE | Opcode::FXRSTOR => self.fx_state()?,
            Opcode::XSAVE | Opcode::XSAVEOPT | Opcode::XRSTOR => Operation::X64XState {
                restore: self.instruction.opcode() == Opcode::XRSTOR,
                wide: self.isa == Isa::X64 && self.instruction.prefixes.rex_w(),
                address: self.address(0, true)?,
            },
            Opcode::XGETBV => Operation::X64Xgetbv,
            Opcode::STMXCSR | Opcode::LDMXCSR => {
                if !self.instruction.operand(0).is_memory() {
                    return Err(DecodeError::Invalid {
                        isa: self.isa,
                        pc: self.pc,
                    });
                }
                Operation::X64Mxcsr {
                    store: self.vector.opcode == Opcode::STMXCSR,
                    address: self.address(0, true)?,
                }
            }
            Opcode::CLC => Operation::X86(X86Operation::CarryFlag(X86CarryOp::Clear)),
            Opcode::STC => Operation::X86(X86Operation::CarryFlag(X86CarryOp::Set)),
            Opcode::CMC => Operation::X86(X86Operation::CarryFlag(X86CarryOp::Complement)),
            Opcode::SAHF => Operation::X86(X86Operation::Sahf),
            Opcode::LAHF => Operation::X86(X86Operation::Lahf),
            Opcode::CLD => Operation::X64DirectionFlag { set: false },
            Opcode::STD => Operation::X64DirectionFlag { set: true },
            Opcode::ENTER => self.x86_enter()?,
            Opcode::XLAT => self.x86_xlat()?,
            Opcode::LOOP => self.x86_loop(None)?,
            Opcode::LOOPZ => self.x86_loop(Some(true))?,
            Opcode::LOOPNZ => self.x86_loop(Some(false))?,
            Opcode::PUSHA | Opcode::PUSHAD if self.isa == Isa::X86 => {
                Operation::X86(X86Operation::PushAll {
                    width: self.stack_width(),
                })
            }
            Opcode::POPA | Opcode::POPAD if self.isa == Isa::X86 => {
                Operation::X86(X86Operation::PopAll {
                    width: self.stack_width(),
                })
            }
            Opcode::DAA => self.x86_bcd(X86BcdOp::Daa)?,
            Opcode::DAS => self.x86_bcd(X86BcdOp::Das)?,
            Opcode::AAA => self.x86_bcd(X86BcdOp::Aaa)?,
            Opcode::AAS => self.x86_bcd(X86BcdOp::Aas)?,
            Opcode::AAM => self.x86_bcd_imm(true)?,
            Opcode::AAD => self.x86_bcd_imm(false)?,
            Opcode::SALC => self.x86_bcd(X86BcdOp::Salc)?,
            Opcode::ARPL => self.x86_arpl()?,
            Opcode::MOV => self.mov()?,
            Opcode::MOVZX | Opcode::MOVSX | Opcode::MOVSXD => self.extend()?,
            Opcode::LEA => Operation::Address {
                destination: self.destination()?,
                address: self.address(1, false)?,
                width: self.width(0)?,
            },
            Opcode::CRC32 => {
                let source_width = self.width(1)?;
                let width = if source_width == Width::Byte {
                    Width::Byte
                } else if self.instruction.prefixes.rex_w() {
                    Width::Double
                } else if self.instruction.prefixes.operand_size() {
                    Width::Half
                } else {
                    source_width
                };
                Operation::X64Crc32 {
                    destination: self.destination()?,
                    source: self.operand(1)?,
                    width,
                }
            }
            Opcode::POPCNT | Opcode::LZCNT | Opcode::TZCNT | Opcode::BSF | Opcode::BSR => {
                Operation::X64BitCount {
                    kind: match self.instruction.opcode() {
                        Opcode::POPCNT => BitCountKind::Popcount,
                        Opcode::LZCNT => BitCountKind::LeadingZero,
                        Opcode::TZCNT => BitCountKind::TrailingZero,
                        Opcode::BSF => BitCountKind::ScanForward,
                        _ => BitCountKind::ScanBackward,
                    },
                    destination: self.destination()?,
                    source: self.operand(1)?,
                    width: if self.instruction.prefixes.rex_w() {
                        Width::Double
                    } else if self.instruction.prefixes.operand_size() {
                        Width::Half
                    } else {
                        Width::Word
                    },
                }
            }
            Opcode::PDEP | Opcode::PEXT => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64BitPermute {
                    kind: if self.instruction.opcode() == Opcode::PDEP {
                        BitPermuteKind::Deposit
                    } else {
                        BitPermuteKind::Extract
                    },
                    destination: self.destination()?,
                    source,
                    mask: self.operand(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::MULX => {
                let high = self.destination()?;
                let Value::Register(low) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Mulx {
                    high,
                    low,
                    source: self.operand(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::RORX | Opcode::SHLX | Opcode::SHRX | Opcode::SARX => Operation::X64ShiftX {
                kind: match self.instruction.opcode() {
                    Opcode::RORX => ShiftXKind::RotateRight,
                    Opcode::SHLX => ShiftXKind::Left,
                    Opcode::SHRX => ShiftXKind::Right,
                    _ => ShiftXKind::Arithmetic,
                },
                destination: self.destination()?,
                source: self.operand(1)?,
                count: self.value(2)?,
                width: self.width(0)?,
            },
            Opcode::ANDN
            | Opcode::BLSI
            | Opcode::BLSMSK
            | Opcode::BLSR
            | Opcode::BEXTR
            | Opcode::BZHI => {
                let kind = match self.instruction.opcode() {
                    Opcode::ANDN => BmiKind::Andn,
                    Opcode::BLSI => BmiKind::Blsi,
                    Opcode::BLSMSK => BmiKind::BlsMask,
                    Opcode::BLSR => BmiKind::BlsReset,
                    Opcode::BEXTR => BmiKind::Bextr,
                    _ => BmiKind::Bzhi,
                };
                let (first, source) = match kind {
                    BmiKind::Andn => {
                        let Value::Register(register) = self.value(1)? else {
                            return Err(self.unsupported());
                        };
                        (Some(register), self.operand(2)?)
                    }
                    BmiKind::Bextr | BmiKind::Bzhi => {
                        let Value::Register(register) = self.value(2)? else {
                            return Err(self.unsupported());
                        };
                        (Some(register), self.operand(1)?)
                    }
                    _ => (None, self.operand(1)?),
                };
                Operation::X64Bmi {
                    kind,
                    destination: self.destination()?,
                    first,
                    source,
                    width: self.width(0)?,
                }
            }
            Opcode::BSWAP => Operation::X64Byteswap {
                destination: self.destination()?,
                width: if self.instruction.prefixes.rex_w() {
                    Width::Double
                } else {
                    Width::Word
                },
            },
            Opcode::MOVBE => Operation::X64Movbe {
                destination: self.operand(0)?,
                source: self.operand(1)?,
                width: self.width(0)?,
            },
            Opcode::BT | Opcode::BTS | Opcode::BTR | Opcode::BTC => {
                let width = if matches!(
                    self.instruction.operand(1),
                    DecodedOperand::ImmediateI8 { .. } | DecodedOperand::ImmediateU8 { .. }
                ) {
                    // yaxpeax 将 BA 立即数形式默认成 64 位；Intel 默认是 32 位。
                    if self.instruction.prefixes.rex_w() {
                        Width::Double
                    } else if self.instruction.prefixes.operand_size() {
                        Width::Half
                    } else {
                        Width::Word
                    }
                } else {
                    self.width(0)?
                };
                Operation::X64BitTest {
                    kind: match self.instruction.opcode() {
                        Opcode::BT => BitTestKind::Test,
                        Opcode::BTS => BitTestKind::Set,
                        Opcode::BTR => BitTestKind::Reset,
                        _ => BitTestKind::Complement,
                    },
                    destination: self.operand(0)?,
                    offset: self.value(1)?,
                    width,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::NOT | Opcode::NEG | Opcode::INC | Opcode::DEC => {
                let kind = match self.instruction.opcode() {
                    Opcode::NOT => UnaryKind::Not,
                    Opcode::NEG => UnaryKind::Neg,
                    Opcode::INC => UnaryKind::Inc,
                    _ => UnaryKind::Dec,
                };
                if self.instruction.prefixes.lock() {
                    let Operand::Memory(address) = self.operand(0)? else {
                        return Err(self.unsupported());
                    };
                    Operation::X64LockedUnary {
                        kind,
                        address,
                        width: self.width(0)?,
                    }
                } else {
                    Operation::X64Unary {
                        kind,
                        destination: self.operand(0)?,
                        width: self.width(0)?,
                    }
                }
            }
            Opcode::CBW | Opcode::CWDE | Opcode::CDQE => {
                if self.instruction.opcode() == Opcode::CDQE && self.isa != Isa::X64 {
                    return Err(self.unsupported());
                }
                let (from, to) = match self.instruction.opcode() {
                    Opcode::CBW => (Width::Byte, Width::Half),
                    Opcode::CWDE => (Width::Half, Width::Word),
                    _ => (Width::Word, Width::Double),
                };
                Operation::Extend {
                    destination: Register::Gpr(0),
                    source: Value::Register(Register::Gpr(0)),
                    from,
                    to,
                    signed: true,
                }
            }
            Opcode::CWD => Operation::X64SignFill { width: Width::Half },
            Opcode::CDQ => Operation::X64SignFill { width: Width::Word },
            Opcode::CQO if self.isa == Isa::X64 => Operation::X64SignFill {
                width: Width::Double,
            },
            Opcode::DIV => Operation::X64Divide {
                kind: DivideKind::Unsigned,
                source: self.operand(0)?,
                width: self.width(0)?,
            },
            Opcode::IDIV => Operation::X64Divide {
                kind: DivideKind::Signed,
                source: self.operand(0)?,
                width: self.width(0)?,
            },
            Opcode::MUL => self.multiply(MultiplyKind::Unsigned)?,
            Opcode::IMUL => self.multiply(MultiplyKind::Signed)?,
            Opcode::SHL | Opcode::SHR | Opcode::SAR => Operation::X64Shift {
                kind: match self.instruction.opcode() {
                    Opcode::SHL => ShiftKind::Left,
                    Opcode::SHR => ShiftKind::Right,
                    _ => ShiftKind::Arithmetic,
                },
                destination: self.operand(0)?,
                count: self.value(1)?,
                width: self.width(0)?,
            },
            Opcode::CMPS | Opcode::SCAS => Operation::X64CompareString {
                kind: if self.instruction.opcode() == Opcode::CMPS {
                    CompareStringKind::Compare
                } else {
                    CompareStringKind::Scan
                },
                repeat: if self.instruction.prefixes.rep() {
                    Some(CompareRepeat::Equal)
                } else if self.instruction.prefixes.repnz() {
                    Some(CompareRepeat::NotEqual)
                } else {
                    None
                },
                address_width: self.address_width(),
                source_segment: if self.instruction.opcode() == Opcode::CMPS {
                    self.segment()
                } else {
                    None
                },
                width: self.width(0)?,
            },
            Opcode::XADD | Opcode::CMPXCHG => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                if self.instruction.opcode() == Opcode::XADD {
                    Operation::X64Xadd {
                        destination: self.operand(0)?,
                        source,
                        width: self.width(0)?,
                        locked: self.instruction.prefixes.lock(),
                    }
                } else {
                    Operation::X64Cmpxchg {
                        destination: self.operand(0)?,
                        source,
                        width: self.width(0)?,
                        locked: self.instruction.prefixes.lock(),
                    }
                }
            }
            Opcode::CMPXCHG8B => {
                let Operand::Memory(address) = self.operand(0)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Cmpxchg8b {
                    address,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::CMPXCHG16B if self.isa == Isa::X64 => {
                let Operand::Memory(address) = self.operand(0)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Cmpxchg16b {
                    address,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::XCHG => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Xchg {
                    destination: self.operand(0)?,
                    source,
                    width: self.width(0)?,
                }
            }
            Opcode::MOVS | Opcode::STOS | Opcode::LODS => Operation::X64String {
                kind: match self.instruction.opcode() {
                    Opcode::MOVS => StringKind::Move,
                    Opcode::STOS => StringKind::Store,
                    _ => StringKind::Load,
                },
                repeat: self.instruction.prefixes.rep(),
                address_width: self.address_width(),
                source_segment: if self.instruction.opcode() == Opcode::STOS {
                    None
                } else {
                    self.segment()
                },
                width: self.width(0)?,
            },
            Opcode::SHLD | Opcode::SHRD => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64DoubleShift {
                    kind: if self.instruction.opcode() == Opcode::SHLD {
                        DoubleShiftKind::Left
                    } else {
                        DoubleShiftKind::Right
                    },
                    destination: self.operand(0)?,
                    source,
                    count: self.value(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::ROL | Opcode::ROR | Opcode::RCL | Opcode::RCR => Operation::X64Rotate {
                kind: match self.instruction.opcode() {
                    Opcode::ROL => RotateKind::Left,
                    Opcode::ROR => RotateKind::Right,
                    Opcode::RCL => RotateKind::CarryLeft,
                    _ => RotateKind::CarryRight,
                },
                destination: self.operand(0)?,
                count: self.value(1)?,
                width: self.width(0)?,
            },
            Opcode::ADC | Opcode::SBB => self.carry_binary()?,
            Opcode::ADD
            | Opcode::SUB
            | Opcode::AND
            | Opcode::OR
            | Opcode::XOR
            | Opcode::CMP
            | Opcode::TEST => self.binary()?,
            Opcode::CALL => self.call()?,
            Opcode::RETURN => self.ret()?,
            Opcode::PUSHF => Operation::X64PushFlags {
                width: self.stack_width(),
            },
            Opcode::POPF => Operation::X64PopFlags {
                width: self.stack_width(),
            },
            Opcode::PUSH => self.push()?,
            Opcode::POP => self.pop()?,
            opcode if opcode.is_setcc() => Operation::X64Set {
                condition: self.condition_code(),
                destination: self.operand(0)?,
            },
            opcode if opcode.is_cmovcc() => Operation::X64Cmov {
                condition: self.condition_code(),
                destination: self.destination()?,
                source: self.operand(1)?,
                width: self.width(0)?,
            },
            Opcode::LEAVE => Operation::X64Leave {
                width: self.stack_width(),
            },
            Opcode::SYSCALL if self.isa == Isa::X64 => Operation::Exit {
                kind: ExitKind::Syscall,
                target: Value::Immediate(self.next_pc()),
                condition: None,
            },
            Opcode::JMP => self.jump(None)?,
            Opcode::JRCXZ if self.isa == Isa::X64 => self.jump(Some(Condition::Zero {
                register: Register::Gpr(1),
                width: Width::Double,
                nonzero: false,
            }))?,
            Opcode::JECXZ => self.jump(Some(Condition::Zero {
                register: Register::Gpr(1),
                width: Width::Word,
                nonzero: false,
            }))?,
            Opcode::JCXZ if self.isa == Isa::X86 => self.jump(Some(Condition::Zero {
                register: Register::Gpr(1),
                width: Width::Half,
                nonzero: false,
            }))?,
            opcode if opcode.is_jcc() => self.jump(Some(Condition::X64(self.condition_code())))?,
            _ => return Err(self.unsupported()),
        })
    }
}
