//! x64 FMA3（6 族 × 3 排列 × 4 精度 = 60 条操作码）译码。
use super::*;

pub(super) const fn is_fma(opcode: Opcode) -> bool {
    fma_spec(opcode).is_some()
}

const fn fma_spec(opcode: Opcode) -> Option<(VectorFmaKind, VectorFmaOrder, Width, bool)> {
    use VectorFmaKind as K;
    use VectorFmaOrder as O;
    use Width as W;
    Some(match opcode {
        Opcode::VFMADD132PS => (K::Add, O::FirstThirdSecond, W::Word, false),
        Opcode::VFMADD132PD => (K::Add, O::FirstThirdSecond, W::Double, false),
        Opcode::VFMADD132SS => (K::Add, O::FirstThirdSecond, W::Word, true),
        Opcode::VFMADD132SD => (K::Add, O::FirstThirdSecond, W::Double, true),
        Opcode::VFMADD213PS => (K::Add, O::SecondFirstThird, W::Word, false),
        Opcode::VFMADD213PD => (K::Add, O::SecondFirstThird, W::Double, false),
        Opcode::VFMADD213SS => (K::Add, O::SecondFirstThird, W::Word, true),
        Opcode::VFMADD213SD => (K::Add, O::SecondFirstThird, W::Double, true),
        Opcode::VFMADD231PS => (K::Add, O::SecondThirdFirst, W::Word, false),
        Opcode::VFMADD231PD => (K::Add, O::SecondThirdFirst, W::Double, false),
        Opcode::VFMADD231SS => (K::Add, O::SecondThirdFirst, W::Word, true),
        Opcode::VFMADD231SD => (K::Add, O::SecondThirdFirst, W::Double, true),

        Opcode::VFMSUB132PS => (K::Sub, O::FirstThirdSecond, W::Word, false),
        Opcode::VFMSUB132PD => (K::Sub, O::FirstThirdSecond, W::Double, false),
        Opcode::VFMSUB132SS => (K::Sub, O::FirstThirdSecond, W::Word, true),
        Opcode::VFMSUB132SD => (K::Sub, O::FirstThirdSecond, W::Double, true),
        Opcode::VFMSUB213PS => (K::Sub, O::SecondFirstThird, W::Word, false),
        Opcode::VFMSUB213PD => (K::Sub, O::SecondFirstThird, W::Double, false),
        Opcode::VFMSUB213SS => (K::Sub, O::SecondFirstThird, W::Word, true),
        Opcode::VFMSUB213SD => (K::Sub, O::SecondFirstThird, W::Double, true),
        Opcode::VFMSUB231PS => (K::Sub, O::SecondThirdFirst, W::Word, false),
        Opcode::VFMSUB231PD => (K::Sub, O::SecondThirdFirst, W::Double, false),
        Opcode::VFMSUB231SS => (K::Sub, O::SecondThirdFirst, W::Word, true),
        Opcode::VFMSUB231SD => (K::Sub, O::SecondThirdFirst, W::Double, true),

        Opcode::VFNMADD132PS => (K::NegAdd, O::FirstThirdSecond, W::Word, false),
        Opcode::VFNMADD132PD => (K::NegAdd, O::FirstThirdSecond, W::Double, false),
        Opcode::VFNMADD132SS => (K::NegAdd, O::FirstThirdSecond, W::Word, true),
        Opcode::VFNMADD132SD => (K::NegAdd, O::FirstThirdSecond, W::Double, true),
        Opcode::VFNMADD213PS => (K::NegAdd, O::SecondFirstThird, W::Word, false),
        Opcode::VFNMADD213PD => (K::NegAdd, O::SecondFirstThird, W::Double, false),
        Opcode::VFNMADD213SS => (K::NegAdd, O::SecondFirstThird, W::Word, true),
        Opcode::VFNMADD213SD => (K::NegAdd, O::SecondFirstThird, W::Double, true),
        Opcode::VFNMADD231PS => (K::NegAdd, O::SecondThirdFirst, W::Word, false),
        Opcode::VFNMADD231PD => (K::NegAdd, O::SecondThirdFirst, W::Double, false),
        Opcode::VFNMADD231SS => (K::NegAdd, O::SecondThirdFirst, W::Word, true),
        Opcode::VFNMADD231SD => (K::NegAdd, O::SecondThirdFirst, W::Double, true),

        Opcode::VFNMSUB132PS => (K::NegSub, O::FirstThirdSecond, W::Word, false),
        Opcode::VFNMSUB132PD => (K::NegSub, O::FirstThirdSecond, W::Double, false),
        Opcode::VFNMSUB132SS => (K::NegSub, O::FirstThirdSecond, W::Word, true),
        Opcode::VFNMSUB132SD => (K::NegSub, O::FirstThirdSecond, W::Double, true),
        Opcode::VFNMSUB213PS => (K::NegSub, O::SecondFirstThird, W::Word, false),
        Opcode::VFNMSUB213PD => (K::NegSub, O::SecondFirstThird, W::Double, false),
        Opcode::VFNMSUB213SS => (K::NegSub, O::SecondFirstThird, W::Word, true),
        Opcode::VFNMSUB213SD => (K::NegSub, O::SecondFirstThird, W::Double, true),
        Opcode::VFNMSUB231PS => (K::NegSub, O::SecondThirdFirst, W::Word, false),
        Opcode::VFNMSUB231PD => (K::NegSub, O::SecondThirdFirst, W::Double, false),
        Opcode::VFNMSUB231SS => (K::NegSub, O::SecondThirdFirst, W::Word, true),
        Opcode::VFNMSUB231SD => (K::NegSub, O::SecondThirdFirst, W::Double, true),

        Opcode::VFMADDSUB132PS => (K::AddSub, O::FirstThirdSecond, W::Word, false),
        Opcode::VFMADDSUB132PD => (K::AddSub, O::FirstThirdSecond, W::Double, false),
        Opcode::VFMADDSUB213PS => (K::AddSub, O::SecondFirstThird, W::Word, false),
        Opcode::VFMADDSUB213PD => (K::AddSub, O::SecondFirstThird, W::Double, false),
        Opcode::VFMADDSUB231PS => (K::AddSub, O::SecondThirdFirst, W::Word, false),
        Opcode::VFMADDSUB231PD => (K::AddSub, O::SecondThirdFirst, W::Double, false),

        Opcode::VFMSUBADD132PS => (K::SubAdd, O::FirstThirdSecond, W::Word, false),
        Opcode::VFMSUBADD132PD => (K::SubAdd, O::FirstThirdSecond, W::Double, false),
        Opcode::VFMSUBADD213PS => (K::SubAdd, O::SecondFirstThird, W::Word, false),
        Opcode::VFMSUBADD213PD => (K::SubAdd, O::SecondFirstThird, W::Double, false),
        Opcode::VFMSUBADD231PS => (K::SubAdd, O::SecondThirdFirst, W::Word, false),
        Opcode::VFMSUBADD231PD => (K::SubAdd, O::SecondThirdFirst, W::Double, false),

        _ => return None,
    })
}

impl X64 {
    pub(super) fn vector_fma(&self) -> Option<Result<Operation, DecodeError>> {
        let (kind, order, width, scalar) = fma_spec(self.vector.opcode)?;
        Some(self.decode_fma(kind, order, width, scalar))
    }

    fn decode_fma(
        &self,
        kind: VectorFmaKind,
        mut order: VectorFmaOrder,
        width: Width,
        scalar: bool,
    ) -> Result<Operation, DecodeError> {
        // `yaxpeax-x86 2.2` 在 long_mode/protected_mode 中误将 0xA9 (VFMADD213SS/SD)
        // 与 0xAB (VFMSUB213SS/SD) 标为 *231*；直接按 3 字节 VEX 操作码高半字节修正排列。
        let bytes = &self.raw_bytes[..usize::from(self.raw_len)];
        if let Some(pos) = bytes.iter().position(|&b| b == 0xc4)
            && let Some(&raw_opcode) = bytes.get(pos + 3)
        {
            order = match raw_opcode & 0xf0 {
                0x90 => VectorFmaOrder::FirstThirdSecond,
                0xa0 => VectorFmaOrder::SecondFirstThird,
                0xb0 => VectorFmaOrder::SecondThirdFirst,
                _ => order,
            };
        }
        let third = if self.instruction.operand(2).is_memory() {
            VectorSource::Memory {
                address: self.address(2, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(2)?)
        };
        Ok(Operation::Vector(VectorOp::Fma {
            kind,
            order,
            destination: self.xmm(0)?,
            second: self.xmm(1)?,
            third,
            width,
            scalar,
        }))
    }
}
