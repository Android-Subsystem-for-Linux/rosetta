//! AES 与 PCLMUL 的原生加密指令发射；目标能力在发布前显式校验。
use super::*;

impl Compiler {
    pub(super) fn vector_crypto_binary(
        &mut self,
        instruction: &Instruction,
        kind: VectorCryptoBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    ) -> Result<(), CompileError> {
        if matches!(kind, VectorCryptoBinary::CarrylessMultiply { .. }) {
            if !self.native_pmull {
                return Err(CompileError::Unsupported(
                    "x64 PCLMUL requires native PMULL",
                ));
            }
        } else if !self.native_aes {
            return Err(CompileError::Unsupported("x64 AES requires native AES"));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let (left, key) = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                (left, register)
            }
            VectorSource::Memory { address, aligned } => {
                self.vector_move(17, left, SimdWidth::Quad)?;
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.x64_read_barrier();
                (17, 16)
            }
        };
        self.vector_crypto_binary_emit(kind, left, key)?;
        self.vector_move(destination, 18, SimdWidth::Quad)
    }

    pub(super) fn vector_crypto_unary(
        &mut self,
        instruction: &Instruction,
        kind: VectorCryptoUnary,
        destination: u8,
        source: VectorSource,
    ) -> Result<(), CompileError> {
        if !self.native_aes {
            return Err(CompileError::Unsupported("x64 AES requires native AES"));
        }
        self.vector_index(destination)?;
        let source = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.x64_read_barrier();
                16
            }
        };
        match kind {
            VectorCryptoUnary::InverseMixColumns => {
                self.code
                    .push_u32(0x4e28_7800 | (u32::from(source) << 5) | 18);
            }
            VectorCryptoUnary::KeyGenAssist(control) => {
                self.vector_crypto_keygen(source, control)?
            }
        }
        self.vector_move(destination, 18, SimdWidth::Quad)
    }

    fn vector_crypto_binary_emit(
        &mut self,
        kind: VectorCryptoBinary,
        left: u8,
        key: u8,
    ) -> Result<(), CompileError> {
        match kind {
            VectorCryptoBinary::Encrypt { last } => {
                self.vector_crypto_zero(18);
                self.code
                    .push_u32(0x4e28_4800 | (u32::from(left) << 5) | 18);
                if !last {
                    self.code.push_u32(0x4e28_6800 | (18 << 5) | 18);
                }
                self.vector_crypto_xor(18, 18, key);
            }
            VectorCryptoBinary::Decrypt { last } => {
                self.vector_crypto_zero(18);
                self.code
                    .push_u32(0x4e28_5800 | (u32::from(left) << 5) | 18);
                if !last {
                    self.code.push_u32(0x4e28_7800 | (18 << 5) | 18);
                }
                self.vector_crypto_xor(18, 18, key);
            }
            VectorCryptoBinary::CarrylessMultiply {
                left_high,
                right_high,
            } => {
                self.vector_move(19, left, SimdWidth::Quad)?;
                self.vector_move(20, key, SimdWidth::Quad)?;
                if left_high {
                    self.vector_crypto_rotate_high(19);
                }
                if right_high {
                    self.vector_crypto_rotate_high(20);
                }
                self.code
                    .push_u32(0x0ee0_e000 | (20 << 16) | (19 << 5) | 18);
            }
        }
        Ok(())
    }

    fn vector_crypto_keygen(&mut self, source: u8, control: u8) -> Result<(), CompileError> {
        self.vector_crypto_zero(18);
        self.code
            .push_u32(0x4e28_4800 | (u32::from(source) << 5) | 18);
        self.constant(23, 0x040b_0e01_0b0e_0104);
        dynasm!(self.code; .arch aarch64; fmov d19, x23);
        self.constant(23, 0x0c03_0609_0306_090c);
        self.vector_insert_general_lane(19, 1, Width::Double, 23);
        self.code
            .push_u32(0x4e00_0000 | (19 << 16) | (18 << 5) | 20);
        self.vector_crypto_zero(19);
        dynasm!(self.code; .arch aarch64; mov w23, u32::from(control));
        self.vector_insert_general_lane(19, 4, Width::Byte, 23);
        self.vector_insert_general_lane(19, 12, Width::Byte, 23);
        self.vector_crypto_xor(18, 20, 19);
        Ok(())
    }

    fn vector_crypto_zero(&mut self, register: u8) {
        let register = u32::from(register);
        self.code
            .push_u32(0x6e20_1c00 | (register << 16) | (register << 5) | register);
    }

    fn vector_crypto_xor(&mut self, destination: u8, left: u8, right: u8) {
        self.code.push_u32(
            0x6e20_1c00
                | (u32::from(right) << 16)
                | (u32::from(left) << 5)
                | u32::from(destination),
        );
    }

    fn vector_crypto_rotate_high(&mut self, register: u8) {
        let register = u32::from(register);
        self.code
            .push_u32(0x6e00_0000 | (8 << 11) | (register << 16) | (register << 5) | register);
    }
}
