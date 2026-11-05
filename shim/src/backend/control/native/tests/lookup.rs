//! 出口查表逐词与完整 live bank 恢复；不把纯模拟恢复当真机信号验收。
use super::*;
use crate::state::JumpLayout;

fn lookup(code: &Artifact) -> std::ops::Range<u32> {
    let table = ldr(17, 28, Frame::TABLES);
    let start = (0..code.code().len() as u32)
        .step_by(4)
        .find(|&offset| word(code, offset) == table)
        .unwrap();
    let end = (start..code.code().len() as u32)
        .step_by(4)
        .find(|&offset| word(code, offset) == 0xd61f_0220)
        .unwrap();
    start..end + 4
}

#[test]
fn direct_exits_index_the_table_with_compile_time_offsets() {
    let pc = 0x12_3456_7000;
    let code = artifact(pc - 0x40, &[0x1400_0010]); // B pc.
    let words: Vec<_> = lookup(&code)
        .step_by(4)
        .map(|offset| word(&code, offset))
        .collect();
    // LDR x17,[x28,#TABLES]; CBZ; 根偏移; LDR x17,[x17,x16]; CBZ; 叶偏移; LDR; CBZ; BR。
    let root = JumpLayout::root_index(pc) as u32 * 8;
    let leaf = JumpLayout::leaf_index(Isa::A64, pc) as u32 * 8;
    assert_eq!(words[0], ldr(17, 28, Frame::TABLES));
    assert_eq!(words[1] & 0xff00_001f, 0xb400_0011);
    assert!(words.contains(&(0xd280_0010 | ((root & 0xffff) << 5))));
    assert!(words.contains(&(0xd280_0010 | ((leaf & 0xffff) << 5))));
    assert_eq!(
        words.iter().filter(|&&word| word == 0xf870_6a31).count(),
        2,
        "two table loads LDR x17,[x17,x16]"
    );
    assert_eq!(*words.last().unwrap(), 0xd61f_0220);
}

#[test]
fn every_lookup_word_recovers_the_committed_target_and_live_bank() {
    // B 的常数目标与 RET 的 X30 目标都在查表期间才写入 Frame.pc（未命中时）。
    for (instruction, pc) in [
        (0x1400_0004, Pc::TargetConstant(0x1010)),
        (0xd65f_03c0, Pc::TargetRegister(30)),
    ] {
        let code = artifact(0x1000, &[instruction]);
        let mut saved = Frame::new(Isa::A64);
        saved.gpr = core::array::from_fn(|index| 0x1000_0000_0000_0000 | index as u64);
        saved.tls = [1, 2, 3, 4];
        saved.pc = 0x7700; // 与目标无关的旧值。
        saved.sp = 0x8800;
        saved.window_base = 0x7f00_0000_0000;
        saved.exit = ExitKind::Syscall.encode(4); // 查表路径不写出口类型。
        saved.flags = 0x8000_0000_0000_0201;
        for nzcv in [0, 0x9] {
            let mut state = native(&saved, nzcv << 28);
            state.sp = saved.window_base + saved.sp;
            state.gpr = core::array::from_fn(|index| 0x2000_0000_0000_0000 | index as u64);
            state.q = core::array::from_fn(|index| [index as u8 + 1; 16]);
            let expected_gpr = core::array::from_fn(|index| {
                if matches!(index, 16 | 17 | 18 | 27 | 28) {
                    saved.gpr[index]
                } else {
                    state.gpr[index]
                }
            });
            for offset in lookup(&code).step_by(4) {
                let point = code
                    .state_points()
                    .iter()
                    .find(|point| point.start <= offset && offset < point.end)
                    .unwrap();
                assert_eq!(
                    (point.pc, point.layout, point.memory),
                    (pc, 0, false),
                    "{instruction:08x} +{offset}"
                );
                let recovered = code.recover(offset, &state, &saved, false).unwrap();
                let target = match pc {
                    Pc::TargetConstant(target) => target,
                    _ => state.gpr[30],
                };
                assert_eq!(recovered.pc, target);
                assert_eq!(recovered.exit, saved.exit);
                assert_eq!(recovered.gpr, expected_gpr);
                assert_eq!(recovered.q, state.q);
                assert_eq!(recovered.sp, saved.sp);
                assert_eq!(recovered.flags, saved.flags | (nzcv << 28));
            }
        }
    }
}
