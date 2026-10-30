//! SHA1/SHA256 的通用 A64 轮函数与 lane 状态合成。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;

impl Compiler {
    pub(super) fn vector_hash(
        &mut self,
        instruction: &Instruction,
        kind: VectorHash,
        destination: u8,
        left: u8,
        right: VectorSource,
        third: Option<u8>,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        self.vector_move(18, left, SimdWidth::Quad)?;
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(19, register, SimdWidth::Quad)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.x64_read_barrier();
                self.vector_move(19, 16, SimdWidth::Quad)?;
            }
        }
        if let Some(third) = third {
            self.vector_index(third)?;
            self.vector_move(31, third, SimdWidth::Quad)?;
        }
        match kind {
            VectorHash::Sha1Rounds(control) => self.sha1_rounds(control),
            VectorHash::Sha1Message1 => self.sha1_message1(),
            VectorHash::Sha1Message2 => self.sha1_message2(),
            VectorHash::Sha1NextE => self.sha1_nexte(),
            VectorHash::Sha256Message1 => self.sha256_message1(),
            VectorHash::Sha256Message2 => self.sha256_message2(),
            VectorHash::Sha256Rounds2 => self.sha256_rounds2(),
        }
        self.vector_move(destination, 18, SimdWidth::Quad)
    }

    fn sha_fmov(&mut self, destination: u8, source: u8) {
        self.code
            .push_u32(0x9e66_0000 | (u32::from(source) << 5) | u32::from(destination));
    }

    fn sha_to_vec(&mut self, destination: u8, source: u8) {
        self.code
            .push_u32(0x9e67_0000 | (u32::from(source) << 5) | u32::from(destination));
    }

    fn sha_load(&mut self, source: u8, index: u8, destination: u8) {
        self.code
            .push_u32(0x4e04_0400 | (u32::from(index) << 19) | (u32::from(source) << 5) | 16);
        self.code
            .push_u32(0x1e26_0000 | (16 << 5) | u32::from(destination));
    }

    fn sha_store(&mut self, destination: u8, index: u8, source: u8) {
        self.vector_insert_general_lane(destination, index, Width::Word, source);
    }

    fn sha1_nexte(&mut self) {
        self.sha_load(18, 3, 16);
        dynasm!(self.code; .arch aarch64; ror w16, w16, 2);
        self.sha_load(19, 3, 17);
        dynasm!(self.code; .arch aarch64; add w16, w16, w17);
        self.sha_store(18, 3, 16);
        for index in 0..3 {
            self.sha_load(19, index, 16);
            self.sha_store(18, index, 16);
        }
    }

    fn sha1_message1(&mut self) {
        self.sha_load(18, 3, 16);
        self.sha_load(18, 2, 17);
        self.sha_load(18, 1, 18);
        self.sha_load(18, 0, 23);
        self.sha_load(19, 3, 24);
        self.sha_load(19, 2, 25);
        dynasm!(self.code; .arch aarch64;
            eor w26, w18, w16;
            eor w25, w25, w23;
            eor w24, w24, w18;
            eor w23, w23, w17
        );
        self.sha_store(18, 3, 26);
        self.sha_store(18, 2, 23);
        self.sha_store(18, 1, 24);
        self.sha_store(18, 0, 25);
    }

    fn sha1_message2(&mut self) {
        self.sha_load(19, 2, 16);
        self.sha_load(19, 1, 17);
        self.sha_load(19, 0, 18);
        for (index, next) in [(3, 20), (2, 21), (1, 22)] {
            self.sha_load(18, index, 23);
            match index {
                3 => dynasm!(self.code; .arch aarch64; eor w23, w23, w16),
                2 => dynasm!(self.code; .arch aarch64; eor w23, w23, w17),
                _ => dynasm!(self.code; .arch aarch64; eor w23, w23, w18),
            }
            dynasm!(self.code; .arch aarch64; ror w23, w23, 31);
            self.sha_store(18, index, 23);
            self.sha_to_vec(next, 23);
        }
        self.sha_load(18, 0, 23);
        self.sha_fmov(24, 20);
        dynasm!(self.code; .arch aarch64; eor w23, w23, w24; ror w23, w23, 31);
        self.sha_store(18, 0, 23);
    }

    fn sha256_theta0(&mut self, value: u8) {
        dynasm!(self.code; .arch aarch64;
            mov w25, W(value);
            ror w26, w25, 7;
            ror w25, w25, 18;
            eor w25, w25, w26;
            lsr w26, W(value), 3;
            eor w25, w25, w26
        );
    }

    fn sha256_theta1(&mut self, value: u8) {
        dynasm!(self.code; .arch aarch64;
            mov w25, W(value);
            ror w26, w25, 17;
            ror w25, w25, 19;
            eor w25, w25, w26;
            lsr w26, W(value), 10;
            eor w25, w25, w26
        );
    }

    fn sha256_message1(&mut self) {
        self.sha_load(19, 0, 16);
        self.sha_load(18, 3, 17);
        self.sha_load(18, 2, 18);
        self.sha_load(18, 1, 23);
        self.sha_load(18, 0, 24);
        self.sha256_theta0(23);
        dynasm!(self.code; .arch aarch64; add w24, w24, w25);
        self.sha_store(18, 0, 24);
        self.sha256_theta0(18);
        dynasm!(self.code; .arch aarch64; add w23, w23, w25);
        self.sha_store(18, 1, 23);
        self.sha256_theta0(17);
        dynasm!(self.code; .arch aarch64; add w18, w18, w25);
        self.sha_store(18, 2, 18);
        self.sha256_theta0(16);
        dynasm!(self.code; .arch aarch64; add w17, w17, w25);
        self.sha_store(18, 3, 17);
    }

    fn sha256_message2(&mut self) {
        self.sha_load(19, 2, 16);
        self.sha_load(19, 3, 17);
        self.sha_load(18, 0, 18);
        self.sha_load(18, 1, 23);
        self.sha_load(18, 2, 24);
        self.sha256_theta1(16);
        dynasm!(self.code; .arch aarch64; add w18, w18, w25);
        self.sha_store(18, 0, 18);
        self.sha_to_vec(20, 18);
        self.sha256_theta1(17);
        dynasm!(self.code; .arch aarch64; add w23, w23, w25);
        self.sha_store(18, 1, 23);
        self.sha_to_vec(21, 23);
        self.sha_fmov(16, 20);
        self.sha256_theta1(16);
        dynasm!(self.code; .arch aarch64; add w24, w24, w25);
        self.sha_store(18, 2, 24);
        self.sha_fmov(17, 21);
        self.sha256_theta1(17);
        self.sha_load(18, 3, 26);
        dynasm!(self.code; .arch aarch64; add w26, w26, w25);
        self.sha_store(18, 3, 26);
    }

    fn sha1_rounds(&mut self, control: u8) {
        for (index, destination) in [(3, 20), (2, 21), (1, 22), (0, 23)] {
            self.sha_load(18, index, 16);
            self.sha_to_vec(destination, 16);
        }
        self.constant(
            24,
            u64::from(
                [0x5a82_7999_u32, 0x6ed9_eba1, 0x8f1b_bcdc, 0xca62_c1d6][usize::from(control & 3)],
            ),
        );
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        for round in 0..4 {
            dynasm!(self.code; .arch aarch64; fmov d29, d20);
            self.sha1_round_function(control);
            dynasm!(self.code; .arch aarch64;
                fmov x23, d20;
                ror w23, w23, 27;
                add w16, w16, w23;
                fmov d28, x16
            );
            self.sha_load(19, 3 - round, 17);
            dynasm!(self.code; .arch aarch64;
                fmov x16, d28;
                add w16, w16, w17;
                add w16, w16, w26;
                add w16, w16, w24;
                fmov d20, x16;
                fmov x26, d23;
                fmov d23, d22;
                fmov x16, d21;
                ror w16, w16, 2;
                fmov d22, x16;
                fmov d21, d29
            );
        }
        for (index, source) in [(3, 20), (2, 21), (1, 22), (0, 23)] {
            self.sha_fmov(16, source);
            self.sha_store(18, index, 16);
        }
    }

    fn sha1_round_function(&mut self, control: u8) {
        dynasm!(self.code; .arch aarch64;
            fmov x16, d21;
            fmov x17, d22;
            fmov x18, d23
        );
        match control & 3 {
            0 => dynasm!(self.code; .arch aarch64;
                and x17, x16, x17;
                mvn x16, x16;
                and x16, x16, x18;
                eor x16, x16, x17
            ),
            2 => dynasm!(self.code; .arch aarch64;
                and x25, x16, x17;
                and x16, x16, x18;
                and x17, x17, x18;
                orr x16, x16, x25;
                eor x16, x16, x17
            ),
            _ => dynasm!(self.code; .arch aarch64; eor x16, x16, x17; eor x16, x16, x18),
        }
    }

    fn sha256_sigma0(&mut self, source: u8) {
        dynasm!(self.code; .arch aarch64;
            fmov x17, D(source);
            ror w23, w17, 2;
            ror w17, w17, 13;
            eor w23, w23, w17;
            ror w17, w17, 9;
            eor w23, w23, w17
        );
    }

    fn sha256_sigma1(&mut self, source: u8) {
        dynasm!(self.code; .arch aarch64;
            fmov x17, D(source);
            ror w23, w17, 6;
            ror w17, w17, 11;
            eor w23, w23, w17;
            ror w17, w17, 14;
            eor w23, w23, w17
        );
    }

    fn sha256_maj(&mut self) {
        dynasm!(self.code; .arch aarch64;
            fmov x16, d20;
            fmov x17, d21;
            fmov x18, d22;
            and x23, x16, x17;
            and x16, x16, x18;
            and x17, x17, x18;
            orr x16, x16, x23;
            eor x16, x16, x17
        );
    }

    fn sha256_rounds2(&mut self) {
        for (source, index, destination) in [
            (19, 3, 20),
            (19, 2, 21),
            (18, 3, 22),
            (18, 2, 23),
            (19, 1, 24),
            (19, 0, 25),
            (18, 1, 26),
            (18, 0, 27),
        ] {
            self.sha_load(source, index, 16);
            self.sha_to_vec(destination, 16);
        }
        for round in 0..2 {
            dynasm!(self.code; .arch aarch64;
                fmov x16, d24;
                fmov x17, d25;
                fmov x18, d26;
                and x17, x16, x17;
                mvn x16, x16;
                and x16, x16, x18;
                eor x16, x16, x17
            );
            self.sha256_sigma1(24);
            dynasm!(self.code; .arch aarch64;
                add w16, w16, w23;
                fmov d28, x16
            );
            self.sha_load(31, round, 17);
            dynasm!(self.code; .arch aarch64;
                fmov x16, d28;
                add w16, w16, w17;
                fmov x23, d27;
                add w16, w16, w23;
                fmov d28, x16
            );
            self.sha256_maj();
            self.sha256_sigma0(20);
            dynasm!(self.code; .arch aarch64;
                add w16, w16, w23;
                fmov x23, d28;
                add w16, w16, w23;
                fmov d29, x16;
                fmov x16, d28;
                fmov x23, d23;
                add w16, w16, w23;
                fmov d30, x16;
                fmov d27, d26;
                fmov d26, d25;
                fmov d25, d24;
                fmov d24, d30;
                fmov d23, d22;
                fmov d22, d21;
                fmov d21, d20;
                fmov d20, d29
            );
        }
        for (index, source) in [(3, 20), (2, 21), (1, 24), (0, 25)] {
            self.sha_fmov(16, source);
            self.sha_store(18, index, 16);
        }
    }
}
