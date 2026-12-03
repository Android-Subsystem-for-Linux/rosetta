//! x64 SHA 扩展的操作数与立即数译码。
use super::*;

impl X64 {
    pub(super) fn vector_hash(&self) -> Result<Operation, DecodeError> {
        let (kind, third) = match self.instruction.opcode() {
            Opcode::SHA1RNDS4 => {
                let Value::Immediate(control) = self.value(2)? else {
                    return Err(self.unsupported());
                };
                (VectorHash::Sha1Rounds(control as u8), None)
            }
            Opcode::SHA1MSG1 => (VectorHash::Sha1Message1, None),
            Opcode::SHA1MSG2 => (VectorHash::Sha1Message2, None),
            Opcode::SHA1NEXTE => (VectorHash::Sha1NextE, None),
            Opcode::SHA256MSG1 => (VectorHash::Sha256Message1, None),
            Opcode::SHA256MSG2 => (VectorHash::Sha256Message2, None),
            Opcode::SHA256RNDS2 => (VectorHash::Sha256Rounds2, Some(0)),
            _ => return Err(self.unsupported()),
        };
        let destination = self.xmm(0)?;
        let right = if self.instruction.operand(1).is_memory() {
            VectorSource::Memory {
                address: self.address(1, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(1)?)
        };
        Ok(Operation::Vector(VectorOp::Hash {
            kind,
            destination,
            left: destination,
            right,
            third,
        }))
    }
}
