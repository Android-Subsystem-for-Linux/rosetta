//! 从真实发射字独立走守卫，不读取或复制 ReturnLabels 的树结构。
use super::*;

fn displacement(word: u32, bits: u32, shift: u32) -> i64 {
    let value = (word >> shift) & ((1 << bits) - 1);
    ((i64::from(value) << (64 - bits)) >> (64 - bits)) * 4
}

pub(super) fn path(artifact: &Artifact, target: u64) -> (usize, usize) {
    let words: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    let load = 0xf940_0000 | ((crate::state::Frame::PC / 8) << 10) | (28 << 5) | 16;
    let mut pc = words.iter().position(|word| *word == load).unwrap() as i64 * 4 + 4;
    let mut scratch = 0u64;
    let mut partitions = 0;
    for steps in 1..256 {
        if artifact.state_points().iter().any(|point| {
            point.start as i64 <= pc && pc < (point.end as i64) && point.pc == Pc::Guest(target)
        }) {
            return (partitions, steps - 1);
        }
        let word = words[pc as usize / 4];
        let mut next = pc + 4;
        if word & 0x7e00_0000 == 0x3600_0000 {
            assert_eq!(word & 31, 16);
            let bit = ((word >> 31) << 5) | ((word >> 19) & 31);
            let nonzero = (word >> 24) & 1 != 0;
            if (target & (1u64 << bit) != 0) == nonzero {
                next = pc + displacement(word, 14, 5);
            }
            partitions += 1;
        } else if word & 0x7e00_0000 == 0x3400_0000 {
            assert_eq!(word & 31, 17);
            assert_ne!(word & (1 << 31), 0, "full64 guard");
            let nonzero = (word >> 24) & 1 != 0;
            if (scratch != 0) == nonzero {
                next = pc + displacement(word, 19, 5);
            }
        } else if word & 0xfc00_0000 == 0x1400_0000 {
            next = pc + displacement(word, 26, 0);
        } else if word & 0xff80_001f == 0xd280_0011 {
            scratch = u64::from((word >> 5) & 65535) << (((word >> 21) & 3) * 16);
        } else if word & 0xff80_001f == 0xf280_0011 {
            let shift = ((word >> 21) & 3) * 16;
            scratch = (scratch & !(65535u64 << shift)) | (u64::from((word >> 5) & 65535) << shift);
        } else if word == 0xca11_0211 {
            scratch ^= target;
        } else {
            panic!("unexpected guard word {word:08x} at {pc:#x}");
        }
        pc = next;
    }
    panic!("guard did not reach {target:#x}");
}
