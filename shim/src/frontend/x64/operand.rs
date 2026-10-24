//! x64 操作数、部分寄存器与有效地址到共享操作的转换。
use super::*;
use yaxpeax_x86::long_mode::{RegSpec, Segment, register_class};

impl X64 {
    pub(super) fn operand(&self, index: u8) -> Result<Operand, DecodeError> {
        if self.instruction.operand(index).is_memory() {
            Ok(Operand::Memory(self.address(index, true)?))
        } else {
            self.value(index).map(Operand::Value)
        }
    }

    fn register(&self, reg: RegSpec) -> Result<Register, DecodeError> {
        let class = reg.class();
        if ![
            register_class::Q,
            register_class::D,
            register_class::W,
            register_class::B,
            register_class::RB,
        ]
        .contains(&class)
        {
            return Err(self.unsupported());
        }
        Ok(if class == register_class::B && reg.num() >= 4 {
            Register::HighByte(reg.num() - 4)
        } else {
            Register::Gpr(reg.num())
        })
    }

    pub(super) fn value(&self, index: u8) -> Result<Value, DecodeError> {
        Ok(match self.instruction.operand(index) {
            DecodedOperand::Register { reg } => Value::Register(self.register(reg)?),
            DecodedOperand::ImmediateI8 { imm } => Value::Immediate(imm as u64),
            DecodedOperand::ImmediateU8 { imm } => Value::Immediate(u64::from(imm)),
            DecodedOperand::ImmediateI16 { imm } => Value::Immediate(imm as u64),
            DecodedOperand::ImmediateU16 { imm } => Value::Immediate(u64::from(imm)),
            DecodedOperand::ImmediateI32 { imm } => Value::Immediate(imm as u64),
            DecodedOperand::ImmediateU32 { imm } => Value::Immediate(u64::from(imm)),
            DecodedOperand::ImmediateI64 { imm } => Value::Immediate(imm as u64),
            DecodedOperand::ImmediateU64 { imm } => Value::Immediate(imm),
            _ => return Err(self.unsupported()),
        })
    }

    pub(super) fn destination(&self) -> Result<Register, DecodeError> {
        match self.instruction.operand(0) {
            DecodedOperand::Register { reg } => self.register(reg),
            _ => Err(self.unsupported()),
        }
    }

    pub(super) fn width(&self, index: u8) -> Result<Width, DecodeError> {
        let size = if let DecodedOperand::Register { reg } = self.instruction.operand(index) {
            Some(reg.width())
        } else {
            self.instruction
                .mem_size()
                .and_then(|size| size.bytes_size())
        };
        match size {
            Some(1) => Ok(Width::Byte),
            Some(2) => Ok(Width::Half),
            Some(4) => Ok(Width::Word),
            Some(8) => Ok(Width::Double),
            _ => Err(self.unsupported()),
        }
    }

    pub(super) fn address(&self, index: u8, segment: bool) -> Result<Address, DecodeError> {
        let (base, index, displacement) = match self.instruction.operand(index) {
            DecodedOperand::AbsoluteU32 { addr } => {
                // 无基址 SIB 在 64 位地址模式仍使用有符号 disp32；67 才是零扩展地址。
                let displacement = if self.instruction.prefixes.address_size() {
                    i64::from(addr)
                } else {
                    i64::from(addr as i32)
                };
                (None, None, displacement)
            }
            DecodedOperand::AbsoluteU64 { addr } => (None, None, addr as i64),
            DecodedOperand::MemDeref { base } => (Some(base), None, 0),
            DecodedOperand::Disp { base, disp } => (Some(base), None, i64::from(disp)),
            DecodedOperand::MemIndexScale { index, scale } => (None, Some((index, scale)), 0),
            DecodedOperand::MemIndexScaleDisp { index, scale, disp } => {
                (None, Some((index, scale)), i64::from(disp))
            }
            DecodedOperand::MemBaseIndexScale { base, index, scale } => {
                (Some(base), Some((index, scale)), 0)
            }
            DecodedOperand::MemBaseIndexScaleDisp {
                base,
                index,
                scale,
                disp,
            } => (Some(base), Some((index, scale)), i64::from(disp)),
            _ => return Err(self.unsupported()),
        };
        let base = match base {
            Some(reg) if reg == RegSpec::rip() || reg == RegSpec::eip() => {
                Value::Immediate(self.next_pc())
            }
            Some(reg) => Value::Register(self.register(reg)?),
            None => Value::Immediate(0),
        };
        let index = index
            .map(|(reg, scale)| {
                Ok(AddressIndex {
                    register: self.register(reg)?,
                    extend: Extend::Lsl,
                    shift: scale.trailing_zeros() as u8,
                })
            })
            .transpose()?;
        Ok(Address {
            base,
            index,
            displacement,
            address32: self.instruction.prefixes.address_size(),
            segment: if segment {
                match self.instruction.prefixes.segment() {
                    Segment::FS => Some(Tls::Fs),
                    Segment::GS => Some(Tls::Gs),
                    _ => None,
                }
            } else {
                None
            },
        })
    }
}
