//! AVX2 VSIB Gather 8 条指令译码与寄存器重叠 `#UD` 校验。
use super::*;

impl X64 {
    pub(super) fn vector_gather(&self) -> Option<Result<Operation, DecodeError>> {
        let (index_width, element_width) = match self.instruction.opcode() {
            Opcode::VGATHERDPS | Opcode::VPGATHERDD => (Width::Word, Width::Word),
            Opcode::VGATHERDPD | Opcode::VPGATHERDQ => (Width::Word, Width::Double),
            Opcode::VGATHERQPS | Opcode::VPGATHERQD => (Width::Double, Width::Word),
            Opcode::VGATHERQPD | Opcode::VPGATHERQQ => (Width::Double, Width::Double),
            _ => return None,
        };
        Some(self.decode_gather(index_width, element_width))
    }

    fn decode_gather(
        &self,
        index_width: Width,
        element_width: Width,
    ) -> Result<Operation, DecodeError> {
        let invalid = || DecodeError::Invalid {
            isa: self.isa,
            pc: self.pc,
        };
        let address_width = self.address_width();
        if address_width == AddressWidth::Bits16 {
            return Err(invalid());
        }
        // `yaxpeax-x86 2.2` 在 `read_sib` 中把 VSIB `index=4`（xmm4/ymm4）误判为无索引，
        // 且对非 SIB ModRM 未抛 `#UD`。直接从原始 3 字节 VEX + ModRM + VSIB 解码。
        let bytes = &self.raw_bytes[..usize::from(self.raw_len)];
        let vex_pos = bytes.iter().position(|&b| b == 0xc4).ok_or_else(invalid)?;
        let tail = bytes.get(vex_pos..).ok_or_else(invalid)?;
        if tail.len() < 6 {
            return Err(invalid());
        }
        let (vex1, vex2, modrm, sib) = (tail[1], tail[2], tail[4], tail[5]);
        let mod_bits = modrm >> 6;
        if mod_bits == 0b11 || (modrm & 7) != 0b100 {
            return Err(invalid());
        }
        let is_x64 = self.isa == Isa::X64;
        let mask = (!vex2 >> 3) & 0xf;
        if !is_x64 && mask >= 8 {
            return Err(invalid());
        }
        let destination = (if is_x64 && (vex1 & 0x80) == 0 { 8 } else { 0 }) | ((modrm >> 3) & 7);
        let index = (if is_x64 && (vex1 & 0x40) == 0 { 8 } else { 0 }) | ((sib >> 3) & 7);
        // Intel SDM：dest、mask、index 任意两者相同编号（无论 xmm/ymm）均触发 #UD。
        if destination == mask || destination == index || mask == index {
            return Err(invalid());
        }
        let b_ext = if is_x64 && (vex1 & 0x20) == 0 { 8 } else { 0 };
        let (base, displacement) =
            self.decode_vsib_base_disp(mod_bits, sib & 7, b_ext, &tail[6..])?;
        Ok(Operation::X64Gather {
            destination,
            mask,
            index,
            base,
            displacement,
            scale: sib >> 6,
            address_width,
            segment: self.segment(),
            index_width,
            element_width,
            wide: self.instruction.prefixes.vex_l(),
        })
    }

    fn decode_vsib_base_disp(
        &self,
        mod_bits: u8,
        base_low: u8,
        b_ext: u8,
        disp_bytes: &[u8],
    ) -> Result<(Value, i64), DecodeError> {
        let invalid = || DecodeError::Invalid {
            isa: self.isa,
            pc: self.pc,
        };
        let base_reg = Value::Register(Register::Gpr(b_ext | base_low));
        match mod_bits {
            0b00 if base_low == 0b101 => {
                let raw: [u8; 4] = disp_bytes.try_into().map_err(|_| invalid())?;
                Ok((Value::Immediate(0), i64::from(i32::from_le_bytes(raw))))
            }
            0b00 if disp_bytes.is_empty() => Ok((base_reg, 0)),
            0b01 if disp_bytes.len() == 1 => Ok((base_reg, i64::from(disp_bytes[0] as i8))),
            0b10 => {
                let raw: [u8; 4] = disp_bytes.try_into().map_err(|_| invalid())?;
                Ok((base_reg, i64::from(i32::from_le_bytes(raw))))
            }
            _ => Err(invalid()),
        }
    }
}
