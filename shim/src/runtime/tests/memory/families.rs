//! 成对与 SIMD 访存：独立模型、原生指令、提交边界恢复和跨页故障互证。

use super::*;

mod cases;
mod faults;
mod matrix;
mod native;
mod recovery;
mod window;
mod writeback;

use cases::{Access, Addressing, Case, Payload};
use window::Window;

fn memory_offset(artifact: &Artifact, source: u32) -> usize {
    let points: Vec<_> = artifact
        .state_points()
        .iter()
        .filter(|point| point.memory)
        .collect();
    assert_eq!(points.len(), 1, "one real memory word for {source:08x}");
    let point = points[0];
    assert_eq!(
        point.end - point.start,
        4,
        "memory metadata must describe exactly one A64 word"
    );
    let offset = point.start as usize;
    let word = u32::from_le_bytes(artifact.code()[offset..offset + 4].try_into().unwrap());
    let family = if source & 0x3a00_0000 == 0x2800_0000 {
        source & 0x3e00_0000
    } else {
        0x3c00_0000
    };
    assert_eq!(
        artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|word| { u32::from_le_bytes(**word) & 0x3e00_0000 == family })
            .count(),
        1,
        "exactly one native pair/SIMD access, including unmarked words",
    );
    // 用原始编码族和真实机器字互证，不读取前端 IR 或按恢复 PC 推测。
    if source & 0x3a00_0000 == 0x2800_0000 {
        assert_eq!(
            word & 0x3e00_0000,
            source & 0x3e00_0000,
            "pair native word {word:08x} source {source:08x}"
        );
        assert_eq!(
            word & 0xc040_0000,
            source & 0xc040_0000,
            "pair width/direction"
        );
    } else {
        assert_ne!(source & (1 << 26), 0, "expected SIMD source");
        assert_eq!(
            word & 0x3e00_0000,
            0x3c00_0000,
            "SIMD single native word {word:08x}"
        );
        let native_bytes = if word & (1 << 23) != 0 {
            16
        } else {
            1 << (word >> 30)
        };
        let literal = source & 0x3b00_0000 == 0x1800_0000;
        let source_bytes = if literal {
            4 << (source >> 30)
        } else if source & (1 << 23) != 0 {
            16
        } else {
            1 << (source >> 30)
        };
        assert_eq!(native_bytes, source_bytes, "SIMD native access width");
        assert_eq!(
            word & (1 << 22) != 0,
            literal || source & (1 << 22) != 0,
            "SIMD native direction"
        );
    }
    offset
}

fn before(case: &Case) -> Frame {
    let mut frame = initial();
    if let Some(base) = case.address.base() {
        set_base(&mut frame, base, 512);
    }
    if let Addressing::Register { index, value, .. } = case.address
        && index != 31
    {
        frame.gpr[index as usize] = value;
    }
    frame
}

fn gpr(frame: &Frame, register: u32) -> u64 {
    if register == 31 {
        0
    } else {
        frame.gpr[register as usize]
    }
}

impl Case {
    fn effective(&self, frame: &Frame) -> usize {
        let base = self.address.base().map_or(0, |register| {
            if register == 31 {
                frame.sp
            } else {
                frame.gpr[register as usize]
            }
        });
        match self.address {
            Addressing::Offset { displacement, .. } | Addressing::Pre { displacement, .. } => {
                base.wrapping_add_signed(displacement) as usize
            }
            Addressing::Post { .. } => base as usize,
            Addressing::Literal(address) => address,
            Addressing::Register {
                index,
                extend,
                shift,
                ..
            } => {
                let value = gpr(frame, index);
                let value = match extend {
                    2 => u64::from(value as u32),
                    3 | 7 => value,
                    6 => (value as i32 as i64) as u64,
                    _ => panic!("independent test addressing option"),
                };
                base.wrapping_add(value.wrapping_shl(shift)) as usize
            }
        }
    }

    fn after(&self, before: &Frame, memory: &mut [u8]) -> Frame {
        let mut after = before.clone();
        after.pc = PC + 4;
        let address = self.effective(before);
        let bytes = self.bytes;
        for (slot, register) in self.payload.registers().iter().copied().enumerate() {
            let range = address + slot * bytes..address + (slot + 1) * bytes;
            match (self.access, self.payload) {
                (Access::Load, Payload::Gpr { signed, .. }) => {
                    let mut value = [0u8; 8];
                    value[..bytes].copy_from_slice(&memory[range]);
                    let value = u64::from_le_bytes(value);
                    if register != 31 {
                        after.gpr[register as usize] = if signed {
                            value as u32 as i32 as i64 as u64
                        } else {
                            value
                        };
                    }
                }
                (Access::Store, Payload::Gpr { .. }) => {
                    memory[range].copy_from_slice(&gpr(before, register).to_le_bytes()[..bytes])
                }
                (Access::Load, Payload::Simd { .. }) => {
                    after.q[register as usize].fill(0);
                    after.q[register as usize][..bytes].copy_from_slice(&memory[range]);
                }
                (Access::Store, Payload::Simd { .. }) => {
                    memory[range].copy_from_slice(&before.q[register as usize][..bytes])
                }
            }
        }
        if let Some((base, displacement)) = self.address.writeback() {
            let suppressed = self.access == Access::Load
                && matches!(self.payload, Payload::Gpr { .. })
                && base != 31
                && self.payload.registers().contains(&base);
            if !suppressed {
                let original = if base == 31 {
                    before.sp
                } else {
                    before.gpr[base as usize]
                };
                set_base(&mut after, base, original.wrapping_add_signed(displacement));
            }
        }
        after
    }
}
