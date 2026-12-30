//! x64 AES 与 PCLMUL 的寄存器/非对齐内存形式译码。
use super::*;

impl X64 {
    pub(super) fn vector_crypto_binary(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::AESENC => VectorCryptoBinary::Encrypt { last: false },
            Opcode::AESENCLAST => VectorCryptoBinary::Encrypt { last: true },
            Opcode::AESDEC => VectorCryptoBinary::Decrypt { last: false },
            Opcode::AESDECLAST => VectorCryptoBinary::Decrypt { last: true },
            Opcode::PCLMULQDQ => {
                let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
                    return Err(self.unsupported());
                };
                VectorCryptoBinary::CarrylessMultiply {
                    left_high: control & 1 != 0,
                    right_high: control & 0x10 != 0,
                }
            }
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::CryptoBinary {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.crypto_source(self.vector.right)?,
        }))
    }

    pub(super) fn vector_crypto_unary(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::AESIMC => VectorCryptoUnary::InverseMixColumns,
            Opcode::AESKEYGENASSIST => {
                let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
                    return Err(self.unsupported());
                };
                VectorCryptoUnary::KeyGenAssist(control as u8)
            }
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::CryptoUnary {
            kind,
            destination: self.xmm(0)?,
            source: self.crypto_source(self.vector.right)?,
        }))
    }

    fn crypto_source(&self, index: u8) -> Result<VectorSource, DecodeError> {
        Ok(if self.instruction.operand(index).is_memory() {
            VectorSource::Memory {
                address: self.address(index, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(index)?)
        })
    }
}
