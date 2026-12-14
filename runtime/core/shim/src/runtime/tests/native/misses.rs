use super::*;

#[test]
fn unadmitted_targets_keep_the_real_call_or_return_event_and_the_live_bank() {
    if Fixture::child(
        "misses::unadmitted_targets_keep_the_real_call_or_return_event_and_the_live_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    let continuation = fixture.publish(CALLER + 4, &[SVC]);
    let callee = fixture.publish(CALLEE, &[0x9100_2400, RET]);
    fixture
        .arena
        .withdraw(Isa::A64, CALLEE, callee.native_entry());
    let input = fixture.input(CALLER);
    let mut expected = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    expected.gpr[30] = CALLER + 4;
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(actual, expected);

    fixture
        .arena
        .admit(Isa::A64, CALLEE, callee.native_entry())
        .unwrap();
    fixture
        .arena
        .withdraw(Isa::A64, CALLER + 4, continuation.native_entry());
    let mut expected = fixture.expected(&input, CALLER + 4, ExitKind::Return, 4);
    expected.gpr[0] += 9;
    expected.gpr[30] = CALLER + 4;
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(actual, expected);
    drop(fixture);
    Fixture::complete();
}

#[test]
fn withdrawn_and_replaced_targets_leave_the_lookup_cache() {
    if Fixture::child("misses::withdrawn_and_replaced_targets_leave_the_lookup_cache") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[0xd61f_0260]); // BR x19.
    let callee = fixture.publish(CALLEE, &[0x9100_2400, SVC]); // ADD x0,x0,#9.
    let mut input = fixture.input(CALLER);
    input.gpr[19] = CALLEE;
    let run = |fixture: &mut Fixture, added: u64| {
        let mut expected = fixture.expected(&input, CALLEE + 8, ExitKind::Syscall, 4);
        expected.gpr[0] += added;
        let mut actual = input.clone();
        assert_eq!(
            fixture.execute(&caller, &mut actual),
            Stop::Boundary(ExitKind::Syscall)
        );
        assert_eq!(actual, expected, "x0 += {added}");
    };
    // 第一次查表后写回缓存，第二次命中缓存。
    run(&mut fixture, 9);
    run(&mut fixture, 9);
    fixture
        .arena
        .withdraw(Isa::A64, CALLEE, callee.native_entry());
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(actual, fixture.expected(&input, CALLEE, ExitKind::Jump, 4));
    fixture
        .arena
        .admit(Isa::A64, CALLEE, callee.native_entry())
        .unwrap();
    run(&mut fixture, 9);
    // 同址换成新产物：缓存里的旧入口不能再命中。
    fixture.publish(CALLEE, &[0x9100_4400, SVC]); // ADD x0,x0,#17.
    run(&mut fixture, 17);
    run(&mut fixture, 17);
    drop(fixture);
    Fixture::complete();
}

/// x64 缓存按字节 PC 把低位插入对齐的基址：生成码写回与撤销清空的必须是同一项。
#[test]
fn x64_withdrawn_and_replaced_targets_leave_the_lookup_cache() {
    if Fixture::child("misses::x64_withdrawn_and_replaced_targets_leave_the_lookup_cache") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish_x64(CALLER, &[0xff, 0xe3]); // jmp rbx
    let callee = fixture.publish_x64(CALLEE + 3, &[0x48, 0x83, 0xc0, 0x09]); // add rax,9
    let mut input = frame(Isa::X64);
    input.pc = CALLER;
    input.gpr[3] = CALLEE + 3;
    input.window_base = fixture.base();
    let run = |fixture: &mut Fixture, added: u64| {
        let mut actual = input.clone();
        assert_eq!(
            fixture.execute(&caller, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            (actual.pc, actual.gpr[0]),
            (CALLEE + 7, input.gpr[0].wrapping_add(added))
        );
    };
    // 第一次查表后写回缓存，第二次命中缓存。
    run(&mut fixture, 9);
    run(&mut fixture, 9);
    fixture
        .arena
        .withdraw(Isa::X64, CALLEE + 3, callee.native_entry());
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!((actual.pc, actual.gpr[0]), (CALLEE + 3, input.gpr[0]));
    fixture
        .arena
        .admit(Isa::X64, CALLEE + 3, callee.native_entry())
        .unwrap();
    run(&mut fixture, 9);
    // 同址换成新产物：缓存里的旧入口不能再命中。
    fixture.publish_x64(CALLEE + 3, &[0x48, 0x83, 0xc0, 0x11]); // add rax,17
    run(&mut fixture, 17);
    run(&mut fixture, 17);
    drop(fixture);
    Fixture::complete();
}

/// 两个映射到同一查找缓存槽的目标：在 table_exit 任意指令处中断写回后，旧 PC
/// 仍必须跳向旧目标，绝不能命中（旧 !PC，新入口）的撕裂项。
#[test]
fn interrupted_lookup_cache_writeback_never_pairs_old_pc_with_new_entry() {
    if Fixture::child(
        "misses::interrupted_lookup_cache_writeback_never_pairs_old_pc_with_new_entry",
    ) {
        return;
    }
    const COLLIDING: u64 = CALLEE + (1 << (crate::state::JumpLayout::LOOKUP_BITS + 2));
    assert_eq!(
        crate::state::JumpLayout::lookup_index(Isa::A64, CALLEE),
        crate::state::JumpLayout::lookup_index(Isa::A64, COLLIDING)
    );
    let mut fixture = Fixture::new();
    let artifact = fixture.artifact(CALLER, &[0xd61f_0260]); // BR x19.
    let caller = fixture.install(artifact.clone());
    fixture.publish(CALLEE, &[0x9100_2400, SVC]); // ADD x0,x0,#9.
    fixture.publish(COLLIDING, &[0x9100_4400, SVC]); // ADD x0,x0,#17.

    let words: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    let table_root = 0xf940_0000 | ((Frame::TABLES / 8) << 10) | (28 << 5) | 17;
    let start = words.iter().position(|&word| word == table_root).unwrap() * 4;
    let end = start
        + words[start / 4..]
            .iter()
            .position(|&word| word == 0xd61f_0220)
            .unwrap()
            * 4;

    let base_input = fixture.input(CALLER);
    let input_for = |target: u64| {
        let mut state = base_input.clone();
        state.gpr[19] = target;
        state
    };
    let mut trapped = 0;
    for offset in (start..end).step_by(4) {
        // 先用 CALLEE 预热该查找缓存槽。
        let mut warm = input_for(CALLEE);
        assert_eq!(
            fixture.execute(&caller, &mut warm),
            Stop::Boundary(ExitKind::Syscall)
        );
        assert_eq!(warm.pc, CALLEE + 8);
        assert_eq!(warm.gpr[0], base_input.gpr[0] + 9);

        // 再跳向同槽碰撞的 COLLIDING，并在 table_exit 的当前指令处中断。
        let trap_caller = fixture.install(artifact.with_trap(offset));
        let mut colliding = input_for(COLLIDING);
        let stop = fixture.execute(&trap_caller, &mut colliding);
        if let Stop::Fault(fault) = stop {
            assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
            trapped += 1;
        }

        // 中断之后立刻再跳向 CALLEE：绝不能错跳到 COLLIDING (+17)。
        let mut after = input_for(CALLEE);
        assert_eq!(
            fixture.execute(&caller, &mut after),
            Stop::Boundary(ExitKind::Syscall),
            "offset={offset}"
        );
        assert_eq!(
            (after.pc, after.gpr[0]),
            (CALLEE + 8, base_input.gpr[0] + 9),
            "torn LookupCache slot observed after interrupting table_exit at offset={offset}"
        );
    }
    assert!(
        trapped >= 10,
        "expected to trap across table_exit writeback, trapped={trapped}"
    );
    drop(fixture);
    Fixture::complete();
}
