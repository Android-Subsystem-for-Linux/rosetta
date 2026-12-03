//! x64 操作码到共享 IR 的穷举分派表；多步骤译码沿用 X64 的各职责方法。
use super::*;

impl X64 {
    pub(super) fn operation(&self) -> Result<Operation, DecodeError> {
        if self.mmx_present() {
            return self.mmx_operation();
        }
        Ok(match self.vector.opcode {
            // `F3 90` 是 PAUSE：自旋等待提示，映射为 A64 的 YIELD。
            Opcode::NOP if self.pause => Operation::Pause,
            Opcode::NOP | Opcode::ENDBR64 => Operation::Nop,
            Opcode::PREFETCHNTA | Opcode::PREFETCH0 | Opcode::PREFETCH1 | Opcode::PREFETCH2 => {
                if self.instruction.operand(0).is_memory() {
                    Operation::Prefetch {
                        address: self.address(0, true)?,
                        hint: match self.vector.opcode {
                            Opcode::PREFETCHNTA => 3,
                            Opcode::PREFETCH0 => 0,
                            Opcode::PREFETCH1 => 2,
                            _ => 4,
                        },
                    }
                } else {
                    Operation::Nop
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
                            length: self.instruction.len().to_const() as u8,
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
            Opcode::CPUID => Operation::X64Cpuid,
            Opcode::FXSAVE | Opcode::FXRSTOR => self.fx_state()?,
            Opcode::XSAVE | Opcode::XRSTOR => Operation::X64XState {
                restore: self.instruction.opcode() == Opcode::XRSTOR,
                wide: self.instruction.prefixes.rex().is_some_and(|rex| rex.w()),
                address: self.address(0, true)?,
            },
            Opcode::XGETBV => Operation::X64Xgetbv,
            Opcode::STMXCSR | Opcode::LDMXCSR => Operation::X64Mxcsr {
                store: self.instruction.opcode() == Opcode::STMXCSR,
                address: self.address(0, true)?,
            },
            Opcode::FNSTCW | Opcode::FLDCW => Operation::X64FpControl {
                store: self.instruction.opcode() == Opcode::FNSTCW,
                environment: false,
                address: self.address(0, true)?,
            },
            Opcode::FNSTENV | Opcode::FLDENV => Operation::X64FpControl {
                store: self.instruction.opcode() == Opcode::FNSTENV,
                environment: true,
                address: self.address(0, true)?,
            },
            Opcode::FNSTSW => {
                let memory = self.instruction.operand(0).is_memory();
                Operation::X64FpStatus {
                    destination: if memory {
                        None
                    } else {
                        Some(self.destination()?)
                    },
                    address: if memory {
                        Some(self.address(0, true)?)
                    } else {
                        None
                    },
                }
            }
            Opcode::FNINIT => Operation::X64FpInit,
            Opcode::FLD => self.x87_load()?,
            Opcode::FILD => self.x87_load_integer()?,
            Opcode::FST | Opcode::FSTP => self.x87_store()?,
            Opcode::FISTTP => self.x87_store_integer()?,
            Opcode::FISTP => self.x87_store_integer()?,
            Opcode::FLD1 => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::One),
            }),
            Opcode::FLDL2T => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::Log2Ten),
            }),
            Opcode::FLDL2E => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::Log2E),
            }),
            Opcode::FLDPI => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::Pi),
            }),
            Opcode::FLDLG2 => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::Log10Two),
            }),
            Opcode::FLDLN2 => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::NaturalLogTwo),
            }),
            Opcode::FLDZ => Operation::X87(X87Operation::Load {
                source: X87Source::Constant(X87Constant::Zero),
            }),
            Opcode::FCHS => Operation::X87(X87Operation::Sign { absolute: false }),
            Opcode::FABS => Operation::X87(X87Operation::Sign { absolute: true }),
            Opcode::FCOMI => self.x87_compare(true, X87CompareResult::Rflags, 0)?,
            Opcode::FCOMIP => self.x87_compare(true, X87CompareResult::Rflags, 1)?,
            Opcode::FUCOMI => self.x87_compare(false, X87CompareResult::Rflags, 0)?,
            Opcode::FUCOMIP => self.x87_compare(false, X87CompareResult::Rflags, 1)?,
            Opcode::FUCOMPP => self.x87_compare(false, X87CompareResult::Status, 2)?,
            Opcode::FADD | Opcode::FADDP | Opcode::FIADD => self.x87_binary(X87Binary::Add)?,
            Opcode::FSUB | Opcode::FSUBP | Opcode::FISUB => self.x87_binary(X87Binary::Subtract)?,
            Opcode::FSUBR | Opcode::FSUBRP | Opcode::FISUBR => {
                self.x87_binary(X87Binary::ReverseSubtract)?
            }
            Opcode::FMUL | Opcode::FMULP | Opcode::FIMUL => self.x87_binary(X87Binary::Multiply)?,
            Opcode::FDIV | Opcode::FDIVP | Opcode::FIDIV => self.x87_binary(X87Binary::Divide)?,
            Opcode::FDIVR | Opcode::FDIVRP | Opcode::FIDIVR => {
                self.x87_binary(X87Binary::ReverseDivide)?
            }
            Opcode::FSQRT => Operation::X87(X87Operation::SquareRoot),
            Opcode::FRNDINT => Operation::X87(X87Operation::RoundIntegral),
            Opcode::FXCH => self.x87_exchange()?,
            Opcode::FNOP => Operation::Nop,
            Opcode::WAIT => Operation::X87(X87Operation::Wait),
            Opcode::CLD => Operation::X64DirectionFlag { set: false },
            Opcode::STD => Operation::X64DirectionFlag { set: true },
            Opcode::MOV => self.mov()?,
            Opcode::MOVSS | Opcode::MOVSD => self.vector_scalar_move()?,
            Opcode::MOVDDUP | Opcode::MOVSHDUP | Opcode::MOVSLDUP => self.vector_duplicate()?,
            Opcode::CVTSS2SD | Opcode::CVTSD2SS => self.vector_convert()?,
            Opcode::CVTSI2SS | Opcode::CVTSI2SD => self.vector_from_integer()?,
            Opcode::CVTSD2SI | Opcode::CVTSS2SI | Opcode::CVTTSD2SI | Opcode::CVTTSS2SI => {
                self.vector_to_integer()?
            }
            Opcode::CVTPS2DQ | Opcode::CVTTPS2DQ | Opcode::CVTPD2DQ | Opcode::CVTTPD2DQ => {
                self.vector_to_packed_integer()?
            }
            Opcode::CVTDQ2PS | Opcode::CVTPS2PD | Opcode::CVTDQ2PD | Opcode::CVTPD2PS => {
                self.vector_packed_convert()?
            }
            Opcode::UCOMISS | Opcode::UCOMISD | Opcode::COMISS | Opcode::COMISD => {
                self.vector_compare()?
            }
            Opcode::CMPSS | Opcode::CMPSD | Opcode::CMPPS | Opcode::CMPPD => {
                self.vector_predicate()?
            }
            Opcode::MINSS | Opcode::MINSD | Opcode::MAXSS | Opcode::MAXSD => {
                self.vector_minmax()?
            }
            Opcode::VPERM2F128
            | Opcode::VPERM2I128
            | Opcode::VPERMQ
            | Opcode::VPERMPD
            | Opcode::VPERMD
            | Opcode::VPERMPS
            | Opcode::VPERMILPS
            | Opcode::VPERMILPD
            | Opcode::VINSERTF128
            | Opcode::VINSERTI128
            | Opcode::VEXTRACTF128
            | Opcode::VEXTRACTI128 => self.vector_permutation()?,
            Opcode::VMASKMOVPS | Opcode::VMASKMOVPD | Opcode::VPMASKMOVD | Opcode::VPMASKMOVQ => {
                self.vector_mask_memory()?
            }
            Opcode::VBROADCASTSS
            | Opcode::VBROADCASTSD
            | Opcode::VBROADCASTF128
            | Opcode::VBROADCASTI128
            | Opcode::VPBROADCASTB
            | Opcode::VPBROADCASTW
            | Opcode::VPBROADCASTD
            | Opcode::VPBROADCASTQ => self.vector_broadcast()?,
            Opcode::MOVLPS
            | Opcode::MOVHPS
            | Opcode::MOVLPD
            | Opcode::MOVHPD
            | Opcode::MOVLHPS
            | Opcode::MOVHLPS => self.vector_partial_transfer()?,
            Opcode::MOVDQA
            | Opcode::MOVDQU
            | Opcode::MOVAPS
            | Opcode::MOVUPS
            | Opcode::MOVAPD
            | Opcode::MOVUPD
            | Opcode::MOVNTDQ
            | Opcode::MOVNTDQA
            | Opcode::MOVNTPS
            | Opcode::MOVNTPD => self.vector_transfer()?,
            Opcode::MOVD | Opcode::MOVQ => self.vector_scalar()?,
            Opcode::PMOVMSKB | Opcode::MOVMSKPS | Opcode::MOVMSKPD => self.vector_mask()?,
            Opcode::PSHUFD
            | Opcode::PSHUFHW
            | Opcode::PSHUFLW
            | Opcode::SHUFPS
            | Opcode::SHUFPD => self.vector_shuffle()?,
            Opcode::PSLLW
            | Opcode::PSLLD
            | Opcode::PSLLQ
            | Opcode::PSRLW
            | Opcode::PSRLD
            | Opcode::PSRLQ
            | Opcode::PSRAW
            | Opcode::PSRAD
            | Opcode::PSLLDQ
            | Opcode::PSRLDQ
            | Opcode::VPSLLVD
            | Opcode::VPSLLVQ
            | Opcode::VPSRLVD
            | Opcode::VPSRLVQ
            | Opcode::VPSRAVD => self.vector_shift()?,
            Opcode::PAND
            | Opcode::PANDN
            | Opcode::POR
            | Opcode::PXOR
            | Opcode::ANDPS
            | Opcode::ANDPD
            | Opcode::ANDNPS
            | Opcode::ANDNPD
            | Opcode::ORPS
            | Opcode::ORPD
            | Opcode::XORPS
            | Opcode::XORPD
            | Opcode::PADDB
            | Opcode::PADDW
            | Opcode::PADDD
            | Opcode::PADDQ
            | Opcode::PSUBB
            | Opcode::PSUBW
            | Opcode::PSUBD
            | Opcode::PSUBQ
            | Opcode::PMULLW
            | Opcode::PMULLD
            | Opcode::PMULHW
            | Opcode::PMULHUW
            | Opcode::PMULDQ
            | Opcode::PMULUDQ
            | Opcode::PMADDWD
            | Opcode::PCMPEQB
            | Opcode::PCMPEQW
            | Opcode::PCMPEQD
            | Opcode::PCMPEQQ
            | Opcode::PCMPGTB
            | Opcode::PCMPGTW
            | Opcode::PCMPGTD
            | Opcode::PCMPGTQ
            | Opcode::PUNPCKLBW
            | Opcode::PUNPCKLWD
            | Opcode::PUNPCKLDQ
            | Opcode::PUNPCKLQDQ
            | Opcode::PUNPCKHBW
            | Opcode::PUNPCKHWD
            | Opcode::PUNPCKHDQ
            | Opcode::PUNPCKHQDQ
            | Opcode::PSHUFB
            | Opcode::PHADDW
            | Opcode::PHADDD
            | Opcode::PHADDSW
            | Opcode::PHSUBW
            | Opcode::PHSUBD
            | Opcode::PHSUBSW
            | Opcode::PMADDUBSW
            | Opcode::PSIGNB
            | Opcode::PSIGNW
            | Opcode::PSIGND
            | Opcode::PMULHRSW
            | Opcode::PACKSSWB
            | Opcode::PACKSSDW
            | Opcode::PACKUSWB
            | Opcode::PACKUSDW
            | Opcode::PADDUSB
            | Opcode::PADDUSW
            | Opcode::PSUBUSB
            | Opcode::PSUBUSW
            | Opcode::PADDSB
            | Opcode::PADDSW
            | Opcode::PSUBSB
            | Opcode::PSUBSW
            | Opcode::PAVGB
            | Opcode::PAVGW
            | Opcode::PSADBW
            | Opcode::UNPCKLPS
            | Opcode::UNPCKHPS
            | Opcode::UNPCKLPD
            | Opcode::UNPCKHPD
            | Opcode::PMINSB
            | Opcode::PMINSW
            | Opcode::PMINSD
            | Opcode::PMINUB
            | Opcode::PMINUW
            | Opcode::PMINUD
            | Opcode::PMAXSB
            | Opcode::PMAXSW
            | Opcode::PMAXSD
            | Opcode::PMAXUB
            | Opcode::PMAXUW
            | Opcode::PMAXUD => self.vector_binary()?,
            Opcode::BLENDVPS | Opcode::BLENDVPD | Opcode::PBLENDVB => self.vector_select()?,
            Opcode::ADDPS
            | Opcode::ADDPD
            | Opcode::ADDSS
            | Opcode::ADDSD
            | Opcode::SUBPS
            | Opcode::SUBPD
            | Opcode::SUBSS
            | Opcode::SUBSD
            | Opcode::MULPS
            | Opcode::MULPD
            | Opcode::MULSS
            | Opcode::MULSD
            | Opcode::DIVPS
            | Opcode::DIVPD
            | Opcode::DIVSS
            | Opcode::DIVSD
            | Opcode::MINPS
            | Opcode::MINPD
            | Opcode::MAXPS
            | Opcode::MAXPD
            | Opcode::HADDPS
            | Opcode::HADDPD
            | Opcode::HSUBPS
            | Opcode::HSUBPD
            | Opcode::ADDSUBPS
            | Opcode::ADDSUBPD => self.vector_fp_binary()?,
            Opcode::VZEROUPPER => Operation::X64ZeroUpper { all: false },
            Opcode::VZEROALL => Operation::X64ZeroUpper { all: true },
            Opcode::PTEST | Opcode::VTESTPS | Opcode::VTESTPD => self.vector_test()?,
            Opcode::ROUNDPS | Opcode::ROUNDPD | Opcode::ROUNDSS | Opcode::ROUNDSD => {
                self.vector_round()?
            }
            Opcode::DPPS => self.vector_dot_product()?,
            Opcode::PCMPESTRI | Opcode::PCMPESTRM | Opcode::PCMPISTRI | Opcode::PCMPISTRM => {
                self.string_compare()?
            }
            Opcode::AESENC
            | Opcode::AESENCLAST
            | Opcode::AESDEC
            | Opcode::AESDECLAST
            | Opcode::PCLMULQDQ => self.vector_crypto_binary()?,
            Opcode::AESIMC | Opcode::AESKEYGENASSIST => self.vector_crypto_unary()?,
            Opcode::SHA1RNDS4
            | Opcode::SHA1MSG1
            | Opcode::SHA1MSG2
            | Opcode::SHA1NEXTE
            | Opcode::SHA256MSG1
            | Opcode::SHA256MSG2
            | Opcode::SHA256RNDS2 => self.vector_hash()?,
            Opcode::PINSRB | Opcode::PINSRW | Opcode::PINSRD | Opcode::PINSRQ => {
                self.vector_insert_general()?
            }
            Opcode::PEXTRB | Opcode::PEXTRW | Opcode::PEXTRD | Opcode::PEXTRQ => {
                self.vector_extract_general()?
            }
            Opcode::SQRTPS | Opcode::SQRTPD | Opcode::SQRTSS | Opcode::SQRTSD | Opcode::RCPPS => {
                self.vector_fp_unary()?
            }
            Opcode::PBLENDW
            | Opcode::BLENDPS
            | Opcode::BLENDPD
            | Opcode::VPBLENDD
            | Opcode::PALIGNR => self.vector_immediate_binary()?,
            Opcode::PMOVSXBW
            | Opcode::PMOVSXBD
            | Opcode::PMOVSXBQ
            | Opcode::PMOVSXWD
            | Opcode::PMOVSXWQ
            | Opcode::PMOVSXDQ
            | Opcode::PMOVZXBW
            | Opcode::PMOVZXBD
            | Opcode::PMOVZXBQ
            | Opcode::PMOVZXWD
            | Opcode::PMOVZXWQ
            | Opcode::PMOVZXDQ => self.vector_widen()?,
            Opcode::PABSB | Opcode::PABSW | Opcode::PABSD => self.vector_unary()?,
            Opcode::MOVZX | Opcode::MOVSX | Opcode::MOVSXD => self.extend()?,
            Opcode::LEA => Operation::Address {
                destination: self.destination()?,
                address: self.address(1, false)?,
                width: self.width(0)?,
            },
            Opcode::CRC32 => {
                let width = if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
                    Width::Double
                } else if self.instruction.prefixes.operand_size() {
                    Width::Half
                } else {
                    self.width(1)?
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
                    width: if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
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
            Opcode::ANDN | Opcode::BLSI | Opcode::BLSMSK | Opcode::BLSR => {
                let kind = match self.instruction.opcode() {
                    Opcode::ANDN => BmiKind::Andn,
                    Opcode::BLSI => BmiKind::Blsi,
                    Opcode::BLSMSK => BmiKind::BlsMask,
                    _ => BmiKind::BlsReset,
                };
                let first = if kind == BmiKind::Andn {
                    let Value::Register(register) = self.value(1)? else {
                        return Err(self.unsupported());
                    };
                    Some(register)
                } else {
                    None
                };
                Operation::X64Bmi {
                    kind,
                    destination: self.destination()?,
                    first,
                    source: if kind == BmiKind::Andn {
                        self.operand(2)?
                    } else {
                        self.operand(1)?
                    },
                    width: self.width(0)?,
                }
            }
            Opcode::BSWAP => Operation::X64Byteswap {
                destination: self.destination()?,
                width: if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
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
                    if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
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
            Opcode::CQO => Operation::X64SignFill {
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
                address32: self.instruction.prefixes.address_size(),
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
            Opcode::CMPXCHG16B => {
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
                address32: self.instruction.prefixes.address_size(),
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
            Opcode::SYSCALL => Operation::Exit {
                kind: ExitKind::Syscall,
                target: Value::Immediate(self.next_pc()),
                condition: None,
            },
            Opcode::JMP => self.jump(None)?,
            Opcode::JRCXZ | Opcode::JECXZ => self.jump(Some(Condition::Zero {
                register: Register::Gpr(1),
                wide: self.instruction.opcode() == Opcode::JRCXZ,
                nonzero: false,
            }))?,
            opcode if opcode.is_jcc() => self.jump(Some(Condition::X64(self.condition_code())))?,
            _ => return Err(self.unsupported()),
        })
    }
}
