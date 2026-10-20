//! 整数寻址与扩展寄存器组合的完整状态对照。

use super::*;

#[test]
fn immediate_load_store_matrix_preserves_full_state() {
    let mut harness = Harness::new("immediate");
    for size in 0..4 {
        for opc in 0..4 {
            if (size == 3 && opc >= 2) || (size == 2 && opc == 3) {
                continue;
            }
            for mode in [0, 1, 3] {
                for offset in [-256i16, -1, 0, 1, 255] {
                    for rn in BANK {
                        for rt in BANK {
                            let word = 0x3800_0000
                                | (size << 30)
                                | (opc << 22)
                                | (((offset as u32) & 511) << 12)
                                | (mode << 10)
                                | (rn << 5)
                                | rt;
                            let mut frame = initial();
                            set_base(&mut frame, rn, 512);
                            let mut expected = frame.clone();
                            expected.pc = PC + 4;
                            let address = if mode == 1 {
                                512
                            } else {
                                (512i64 + i64::from(offset)) as usize
                            };
                            let mut memory = memory::<2048>();
                            let mut expected_memory = memory;
                            if mode != 0 && !(opc != 0 && rn == rt && rn != 31) {
                                set_base(&mut expected, rn, (512i64 + i64::from(offset)) as u64);
                            }
                            if opc == 0 {
                                let value = if rt == 31 { 0 } else { frame.gpr[rt as usize] };
                                expected_memory[address..address + (1 << size)]
                                    .copy_from_slice(&value.to_le_bytes()[..1 << size]);
                            } else if rt != 31 {
                                expected.gpr[rt as usize] = loaded(&memory[address..], size, opc);
                            }
                            assert_eq!(
                                harness.execute(word, &mut frame, &mut memory),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{word:08x}"
                            );
                            architectural_eq(&frame, &expected);
                            assert_eq!(memory, expected_memory, "{word:08x}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn register_offset_extensions_and_aliases_use_original_inputs() {
    let mut harness = Harness::new("register");
    for size in 0..4 {
        for opc in [0, 1, 2, 3] {
            if (size == 3 && opc >= 2) || (size == 2 && opc == 3) {
                continue;
            }
            for option in [2, 3, 6, 7] {
                for scaled in [0, 1] {
                    for index_value in [3u64, 0xffff_ffff_ffff_fffd, 0x1234_5678_0000_0003] {
                        for (rn, rm, rt) in [
                            (1, 2, 0),
                            (16, 17, 18),
                            (27, 28, 16),
                            (17, 18, 28),
                            (31, 16, 17),
                            (18, 16, 16),
                            (16, 17, 17),
                            (1, 2, 1),
                            (1, 31, 31),
                        ] {
                            // Huge 64-bit indices intentionally wrap into this private guest window.
                            let raw_index = if rm == 31 { 0 } else { index_value };
                            let index = match option {
                                2 => u64::from(raw_index as u32),
                                6 => raw_index as u32 as i32 as i64 as u64,
                                _ => raw_index,
                            };
                            let index = index.wrapping_shl(if scaled == 1 { size } else { 0 });
                            let logical_base = 512u64.wrapping_sub(index);
                            if rn == 31 && logical_base & 15 != 0 {
                                continue;
                            }
                            let mut frame = initial();
                            if rm != 31 {
                                frame.gpr[rm as usize] = index_value;
                            }
                            set_base(&mut frame, rn, logical_base);
                            let mut expected = frame.clone();
                            expected.pc = PC + 4;
                            let mut memory = memory::<2048>();
                            let mut expected_memory = memory;
                            if opc == 0 {
                                let value = if rt == 31 { 0 } else { frame.gpr[rt as usize] };
                                expected_memory[512..512 + (1 << size)]
                                    .copy_from_slice(&value.to_le_bytes()[..1 << size]);
                            } else if rt != 31 {
                                expected.gpr[rt as usize] = loaded(&memory[512..], size, opc);
                            }
                            let word = 0x3820_0800
                                | (size << 30)
                                | (opc << 22)
                                | (rm << 16)
                                | (option << 13)
                                | (scaled << 12)
                                | (rn << 5)
                                | rt;
                            assert_eq!(
                                harness.execute(word, &mut frame, &mut memory),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "{word:08x}"
                            );
                            architectural_eq(&frame, &expected);
                            assert_eq!(memory, expected_memory, "{word:08x}");
                        }
                    }
                }
            }
        }
    }
}
