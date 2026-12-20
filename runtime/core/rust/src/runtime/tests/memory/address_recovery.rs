//! 寄存器偏移与 PC 相对载入在每条原生指令处的恢复。

use super::*;

#[test]
fn register_and_literal_accesses_recover_the_committed_address_and_result() {
    let mut cases = Vec::new();
    for (size, opc, rn, rm, rt, option, scaled, index) in [
        (3, 1, 1, 2, 0, 3, 1, 3u64),
        (3, 0, 1, 2, 0, 3, 1, 3),
        (3, 1, 16, 17, 18, 7, 0, u64::MAX - 3),
        (3, 0, 16, 17, 18, 7, 0, u64::MAX - 3),
        (1, 2, 18, 16, 17, 6, 1, 0xffff_fffc),
        (0, 3, 27, 28, 16, 2, 0, 0x1234_5678_0000_0003),
        (3, 1, 31, 16, 17, 3, 1, 0),
        (3, 0, 31, 16, 17, 3, 1, 0),
        (3, 1, 16, 17, 17, 3, 0, 3),
        (3, 0, 16, 17, 17, 3, 0, 3),
    ] {
        let extended = match option {
            2 => u64::from(index as u32),
            6 => index as u32 as i32 as i64 as u64,
            _ => index,
        };
        let offset = extended.wrapping_shl(if scaled == 1 { size } else { 0 });
        let mut before = initial();
        before.pc = PC;
        before.gpr[rm as usize] = index;
        set_base(&mut before, rn, 512u64.wrapping_sub(offset));
        let word = 0x3820_0800
            | (size << 30)
            | (opc << 22)
            | (rm << 16)
            | (option << 13)
            | (scaled << 12)
            | (rn << 5)
            | rt;
        cases.push((word, before, 512usize, size, opc));
    }
    for (opc, rt) in [(0, 0), (1, 16), (2, 18), (1, 31)] {
        let mut before = initial();
        before.pc = PC;
        let word =
            0x1800_0000 | (opc << 30) | (((((512i64 - PC as i64) / 4) as u32) & 0x7ffff) << 5) | rt;
        cases.push((
            word,
            before,
            512,
            if opc == 1 { 3 } else { 2 },
            if opc == 2 { 2 } else { 1 },
        ));
    }
    let mut harness = Harness::new("address-recovery");
    let mut captures = 0;
    let mut unreachable = 0;
    for (word, before, address, size, opc) in cases {
        let rt = word & 31;
        let data = memory::<8192>();
        let mut after = before.clone();
        after.pc = PC + 4;
        let mut committed_memory = data;
        if opc == 0 {
            let value = if rt == 31 { 0 } else { before.gpr[rt as usize] };
            committed_memory[address..address + (1 << size)]
                .copy_from_slice(&value.to_le_bytes()[..1 << size]);
        } else if rt != 31 {
            after.gpr[rt as usize] = loaded(&data[address..], size, opc);
        }
        let artifact = harness.artifact(word);
        let memory_end = artifact
            .state_points()
            .iter()
            .find(|p| p.memory)
            .unwrap()
            .end as usize;
        for offset in (0..artifact.code().len()).step_by(4) {
            let code = harness.publish(word, artifact.with_trap(offset));
            let mut state = before.clone();
            let mut data = data;
            let stop = unsafe {
                harness
                    .thread
                    .run(&code, &mut state, data.as_mut_ptr() as u64)
            }
            .unwrap();
            match stop {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{word:08x} native {offset}");
                    let committed = offset >= memory_end;
                    architectural_eq(&state, if committed { &after } else { &before });
                    assert_eq!(
                        data,
                        if committed {
                            committed_memory
                        } else {
                            memory()
                        }
                    );
                    captures += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => unreachable += 1,
                other => panic!("{word:08x} native {offset}: {other:?}"),
            }
        }
    }
    eprintln!("register/literal recovery: {captures} native captures; {unreachable} unreachable");
    assert!(captures > 100);
}
