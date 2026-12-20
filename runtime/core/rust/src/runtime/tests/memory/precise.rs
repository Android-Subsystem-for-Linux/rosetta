//! 故障前后状态与每个可达 native 位置的精确恢复。

use super::*;

#[test]
fn each_native_memory_step_recovers_without_repeating_guest_access() {
    let mut harness = Harness::new("precise");
    let mut captured = 0;
    let mut unreachable = 0;
    for (size, opc, rn, rt, mode, offset) in [
        (3, 1, 1, 16, 3, 8i16),
        (3, 1, 16, 18, 1, 8),
        (0, 3, 28, 27, 3, -1),
        (1, 2, 17, 16, 1, -1),
        (2, 2, 18, 17, 3, -8),
        (3, 1, 31, 16, 3, -16),
        (3, 1, 31, 31, 1, 1),
        (3, 0, 28, 16, 3, 8),
        (0, 0, 17, 18, 1, -1),
        (3, 0, 1, 1, 3, 8),
        (3, 0, 16, 16, 1, 8),
        (3, 0, 31, 31, 1, 1),
        (3, 1, 16, 16, 3, 8),
        (3, 1, 28, 28, 1, 8),
        (0, 1, 16, 18, 0, -1),
    ] {
        let word = 0x3800_0000
            | (size << 30)
            | (opc << 22)
            | (((offset as u32) & 511) << 12)
            | (mode << 10)
            | (rn << 5)
            | rt;
        let before_base = if mode == 3 {
            (512i64 - i64::from(offset)) as u64
        } else if mode == 0 {
            513
        } else {
            512
        };
        let mut before = initial();
        set_base(&mut before, rn, before_base);
        let mut after = before.clone();
        after.pc = PC + 4;
        if mode != 0 && !(opc != 0 && rn == rt && rn != 31) {
            set_base(
                &mut after,
                rn,
                before_base.wrapping_add_signed(i64::from(offset)),
            );
        }
        if opc != 0 && rt != 31 {
            after.gpr[rt as usize] = loaded(&memory::<2048>()[512..], size, opc);
        }
        let artifact = harness.artifact(word);
        let memory_end = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .expect("one guest data access")
            .end as usize;
        for offset in (0..artifact.code().len()).step_by(4) {
            let instrumented = artifact.with_trap(offset);
            let executable = harness.publish(word, instrumented);
            let mut frame = before.clone();
            let mut memory = memory::<2048>();
            let result = unsafe {
                harness
                    .thread
                    .run(&executable, &mut frame, memory.as_mut_ptr() as u64)
            }
            .unwrap();
            match result {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{word:08x} native {offset}");
                    let committed = offset >= memory_end;
                    assert_eq!(frame.pc, if committed { PC + 4 } else { PC });
                    let mut expected = if committed {
                        after.clone()
                    } else {
                        before.clone()
                    };
                    expected.pc = if committed { PC + 4 } else { PC };
                    architectural_eq(&frame, &expected);
                    let mut expected_memory = super::memory::<2048>();
                    if committed && opc == 0 {
                        let value = if rt == 31 { 0 } else { before.gpr[rt as usize] };
                        expected_memory[512..512 + (1 << size)]
                            .copy_from_slice(&value.to_le_bytes()[..1 << size]);
                    }
                    assert_eq!(memory, expected_memory);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    unreachable += 1;
                }
                other => panic!("{word:08x} native {offset}: {other:?}"),
            }
        }
    }
    eprintln!(
        "memory precise: {captured} native captures; {unreachable} unreachable exit-stub positions"
    );
    assert!(captured > 100);
}

#[test]
fn failed_pre_post_index_access_does_not_update_base_or_data() {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize };
    let mapped = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page * 2,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(mapped, libc::MAP_FAILED);
    assert_eq!(
        unsafe { libc::mprotect(mapped.cast::<u8>().add(page).cast(), page, libc::PROT_NONE) },
        0
    );
    let mut harness = Harness::new("fault");
    for opc in [0, 1, 2] {
        for (rn, rt) in [
            (1, 0),
            (16, 17),
            (17, 16),
            (18, 28),
            (27, 18),
            (28, 27),
            (31, 16),
            (31, 31),
            (16, 16),
        ] {
            for mode in [0, 1, 3] {
                let size = if opc == 2 { 2 } else { 3 };
                let offset = if mode == 3 { 16u32 } else { 0 };
                let base = if mode == 3 { page - 16 } else { page } as u64;
                let mut frame = initial();
                set_base(&mut frame, rn, base);
                let mut expected = frame.clone();
                expected.pc = PC;
                let word = 0x3800_0000
                    | (size << 30)
                    | (opc << 22)
                    | (offset << 12)
                    | (mode << 10)
                    | (rn << 5)
                    | rt;
                let executable = harness.publish(word, harness.artifact(word));
                let Stop::Fault(fault) =
                    unsafe { harness.thread.run(&executable, &mut frame, mapped as u64) }.unwrap()
                else {
                    panic!("fault suppressed {word:08x}")
                };
                assert_eq!(
                    (fault.signal(), fault.address()),
                    (libc::SIGSEGV, page as u64),
                    "{word:08x}"
                );
                architectural_eq(&frame, &expected);
            }
        }
    }
    assert_eq!(unsafe { libc::munmap(mapped, page * 2) }, 0);
}
