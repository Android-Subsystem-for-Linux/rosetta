use super::arithmetic::{native_alu, native_alu32, rflags, rflags32};
use super::*;

pub(super) fn expected(case: usize, pc: u64) -> Frame {
    let isa = source(case).isa();
    let mut frame = initial(isa);
    frame.pc = pc;
    if case == 15 {
        frame.sp = 0x0102_0304_1234_abf0;
    }
    if case == 16 {
        frame.flags = 0x4000_0000;
    }
    if case >= 18 {
        if isa == Isa::A64 {
            frame.gpr[if case == 24 { 18 } else { 1 }] = 8;
        } else {
            frame.gpr[3] = 8;
        }
    }
    if case == 27 {
        frame.sp = 8;
    }
    match case {
        0 => {
            if pc >= BASE + 4 {
                frame.gpr[0] = frame.gpr[1];
            }
            if pc >= BASE + 8 {
                let (value, flags) = native_alu(frame.gpr[17], 4095, 0);
                frame.gpr[16] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 12 {
                frame.sp -= 16;
            }
        }
        1 => {
            if pc >= BASE + 3 {
                let (value, flags) = rflags(frame.gpr[0], frame.gpr[3], 0);
                frame.gpr[0] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 6 {
                let (value, flags) = rflags(frame.gpr[1], frame.gpr[1], 2);
                frame.gpr[1] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 13 {
                let (value, flags) = rflags(frame.gpr[2], u64::MAX - 1, 1);
                frame.gpr[2] = value;
                frame.flags = flags;
            }
        }
        2 => {
            if pc != BASE {
                assert_eq!(pc, frame.gpr[30]);
                frame.gpr[30] = BASE + 4;
            }
        }
        3 => {
            frame.gpr[1] = 0;
        }
        4 => {
            if pc > BASE {
                frame.gpr[16] = frame.gpr[17]
                    .wrapping_mul(frame.gpr[27])
                    .wrapping_add(frame.gpr[28]);
            }
        }
        5 => {
            if pc > BASE {
                frame.sp = frame.sp.wrapping_add(frame.gpr[16]);
            }
        }
        6 => {
            if pc > BASE {
                let mask = 0x1fffu64 << 7;
                frame.gpr[18] = (frame.gpr[18] & !mask) | ((frame.gpr[17] << 7) & mask);
            }
        }
        7 => {
            if pc > BASE {
                frame.flags = 0x9000_0000;
            }
        }
        8 => {
            if pc > BASE {
                frame.gpr[18] = u64::from_le_bytes(frame.q[16][..8].try_into().unwrap());
            }
        }
        9 => {
            if pc > BASE {
                frame.q[16][..8].copy_from_slice(&frame.gpr[18].to_le_bytes());
                frame.q[16][8..].fill(0);
            }
        }
        10 => {
            if pc > BASE {
                frame.q[31][..8].copy_from_slice(&frame.gpr[28].to_le_bytes());
                frame.q[31][8..].copy_from_slice(&frame.gpr[28].to_le_bytes());
            }
        }
        11 => {
            if pc > BASE {
                frame.q[31][8..].copy_from_slice(&frame.gpr[27].to_le_bytes());
            }
        }
        12 => {
            if pc > BASE {
                frame.gpr[18] = i32::from_le_bytes(frame.q[31][12..].try_into().unwrap()) as u64;
            }
        }
        13 => {
            if pc > BASE {
                frame.gpr[28] = (frame.gpr[28] & !(0xffffu64 << 32)) | (0x1234u64 << 32);
            }
        }
        14 => {
            if pc >= BASE + 2 {
                let (value, flags) = rflags32(frame.gpr[0], frame.gpr[3], 0);
                frame.gpr[0] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 4 {
                let (value, flags) = rflags32(frame.gpr[1], frame.gpr[1], 2);
                frame.gpr[1] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 10 {
                let (value, flags) = rflags32(frame.gpr[2], u64::MAX - 1, 1);
                frame.gpr[2] = value;
                frame.flags = flags;
            }
        }
        15 => {
            if pc >= BASE + 4 {
                frame.gpr[0] = frame.gpr[1];
            }
            if pc >= BASE + 8 {
                let (value, flags) = native_alu32(frame.gpr[17], 4095, 0);
                frame.gpr[16] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 12 {
                frame.sp = u64::from((frame.sp as u32).wrapping_sub(16));
            }
        }
        16 => {
            if pc > BASE {
                frame.flags = native_alu(frame.gpr[16], 17, 1).1;
            }
        }
        17 => {}
        18 | 19 | 23 | 24 | 26 => {
            if pc > BASE {
                let (index, value) = match case {
                    18 => (16, LOADED),
                    19 => (18, u64::from(LOADED as u8)),
                    23 => (16, u64::from(LOADED as u32)),
                    24 => (18, LOADED),
                    26 => (27, u64::from(LOADED as u16)),
                    _ => unreachable!(),
                };
                frame.gpr[index] = value;
            }
        }
        20..=22 => {
            if pc > BASE {
                frame.gpr[0] = match case {
                    20 => (frame.gpr[0] & !255) | (LOADED & 255),
                    21 => (frame.gpr[0] & !65535) | (LOADED & 65535),
                    22 => u64::from(LOADED as u32),
                    _ => unreachable!(),
                };
            }
        }
        25 => {
            if pc >= BASE + 10 {
                frame.gpr[0] = CHANGED;
            }
            if pc >= BASE + 12 {
                frame.gpr[0] = (frame.gpr[0] & !255) | (LOADED & 255);
            }
        }
        27 => {}
        28 => {
            if pc >= BASE + 4 {
                frame.gpr[0] = 2;
            }
            for (register, value) in frame.gpr.iter_mut().enumerate().take(5).skip(1) {
                if pc >= BASE + 4 + 4 * register as u64 {
                    *value += 1;
                }
            }
            // 陷阱在首次到达处触发，循环内的点都停在第一圈。
            if pc >= BASE + 24 {
                (frame.gpr[0], frame.flags) = native_alu(2, 1, 1);
            }
            if pc >= BASE + 28 {
                (frame.gpr[0], frame.flags) = native_alu(1, 1, 1);
            }
        }
        29 => {
            if pc > BASE {
                frame.gpr[1] = BASE + (5 << 12);
            }
        }
        30 => {
            if pc >= BASE + 4 {
                frame.gpr[28] += 0x18;
            }
            if pc >= BASE + 8 {
                frame.flags = native_alu32(frame.gpr[26], 0xb9, 1).1;
            }
            if pc >= BASE + 12 {
                (frame.gpr[2], frame.flags) = native_alu(frame.gpr[3], 0x1000, 1);
            }
        }
        31 => {
            if pc > BASE {
                frame.gpr[0] = BASE + 7 + 0x1234_5678;
            }
        }
        32 => {
            if pc > BASE {
                frame.gpr[0] = frame.gpr[3]
                    .wrapping_add(frame.gpr[1] << 2)
                    .wrapping_add(0x12345);
            }
        }
        _ => unreachable!(),
    }
    frame
}
