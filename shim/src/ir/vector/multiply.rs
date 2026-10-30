//! 整数向量乘积的取位、偶数lane扩宽和成对加和；所有结果按目标宽度回绕。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorMultiply {
    Low16,
    Low32,
    HighSigned16,
    HighUnsigned16,
    EvenSigned32,
    EvenUnsigned32,
    PairAddSigned16,
    RoundedHighSigned16,
    PairAddUnsignedSigned8Saturating,
}

impl VectorMultiply {
    pub fn evaluate(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let bytes = match self {
            Self::Low16
            | Self::HighSigned16
            | Self::HighUnsigned16
            | Self::RoundedHighSigned16
            | Self::PairAddUnsignedSigned8Saturating => 2,
            Self::Low32 | Self::PairAddSigned16 => 4,
            Self::EvenSigned32 | Self::EvenUnsigned32 => 8,
        };
        let mut result = [0; 16];
        for lane in 0..16 / bytes {
            let value = self.lane(&left, &right, lane).to_le_bytes();
            result[lane * bytes..(lane + 1) * bytes].copy_from_slice(&value[..bytes]);
        }
        result
    }

    fn lane(self, left: &[u8; 16], right: &[u8; 16], lane: usize) -> u64 {
        match self {
            Self::Low16 => u64::from(Self::word(left, lane).wrapping_mul(Self::word(right, lane))),
            Self::HighSigned16 => (Self::signed_product(left, right, lane) >> 16) as u64,
            Self::HighUnsigned16 => u64::from(
                (u32::from(Self::word(left, lane)) * u32::from(Self::word(right, lane))) >> 16,
            ),
            Self::Low32 => {
                u64::from(Self::dword(left, lane).wrapping_mul(Self::dword(right, lane)))
            }
            Self::EvenSigned32 => {
                let a = i64::from(Self::dword(left, lane * 2) as i32);
                let b = i64::from(Self::dword(right, lane * 2) as i32);
                (a * b) as u64
            }
            Self::EvenUnsigned32 => {
                u64::from(Self::dword(left, lane * 2)) * u64::from(Self::dword(right, lane * 2))
            }
            Self::PairAddSigned16 => Self::signed_product(left, right, lane * 2)
                .wrapping_add(Self::signed_product(left, right, lane * 2 + 1))
                as u64,
            Self::RoundedHighSigned16 => {
                ((Self::signed_product(left, right, lane) + 0x4000) >> 15) as u64
            }
            Self::PairAddUnsignedSigned8Saturating => {
                let product = |index| i32::from(left[index]) * i32::from(right[index] as i8);
                let value = (product(lane * 2) + product(lane * 2 + 1))
                    .clamp(i32::from(i16::MIN), i32::from(i16::MAX));
                u64::from((value as i16) as u16)
            }
        }
    }

    fn word(value: &[u8; 16], lane: usize) -> u16 {
        u16::from_le_bytes([value[lane * 2], value[lane * 2 + 1]])
    }

    fn dword(value: &[u8; 16], lane: usize) -> u32 {
        u32::from_le_bytes(core::array::from_fn(|byte| value[lane * 4 + byte]))
    }

    fn signed_product(left: &[u8; 16], right: &[u8; 16], lane: usize) -> i32 {
        i32::from(Self::word(left, lane) as i16) * i32::from(Self::word(right, lane) as i16)
    }
}
