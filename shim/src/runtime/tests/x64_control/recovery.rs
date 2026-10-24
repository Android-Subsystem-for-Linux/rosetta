use super::*;

#[derive(Clone, Copy, Debug)]
enum FaultStage {
    TargetRead,
    StackWrite,
    TargetBeforeStack,
    ReturnRead,
}

#[test]
fn real_memory_faults_preserve_the_instruction_pc_and_old_stack_pointer() {
    let mut fixture = Fixture::new(65536);
    for stage in [
        FaultStage::TargetRead,
        FaultStage::StackWrite,
        FaultStage::TargetBeforeStack,
        FaultStage::ReturnRead,
    ] {
        fault(&mut fixture, stage);
    }
}

fn fault(fixture: &mut Fixture, stage: FaultStage) {
    let target_slot = 0x2000;
    let target = 0x4321;
    let returning = matches!(stage, FaultStage::ReturnRead);
    let bytes: &[u8] = if returning {
        &[0xc2, 0xff, 0xff]
    } else {
        &[0xff, 0x10]
    };
    let code = fixture.code(PC, bytes);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = target_slot;
    fixture.write(target_slot, target);
    fixture.write(STACK - 8, MARKER);
    fixture.write(STACK, target);
    let before = state.clone();
    let memory = fixture.bytes();
    let page = fixture.memory.page_size();
    let mut guards = Vec::new();
    if matches!(
        stage,
        FaultStage::TargetRead | FaultStage::TargetBeforeStack
    ) {
        guards.push(target_slot as usize);
    }
    if matches!(
        stage,
        FaultStage::StackWrite | FaultStage::TargetBeforeStack
    ) {
        guards.push(STACK as usize - page);
    }
    if returning {
        guards.push(STACK as usize);
    }
    for &offset in &guards {
        fixture
            .memory
            .protect(offset, page, libc::PROT_NONE)
            .unwrap();
    }
    let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
        panic!("{stage:?} did not fault");
    };
    for &offset in &guards {
        fixture
            .memory
            .protect(offset, page, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
    }
    assert_eq!(fault.signal(), libc::SIGSEGV, "{stage:?}");
    let address = match stage {
        FaultStage::TargetRead | FaultStage::TargetBeforeStack => target_slot,
        FaultStage::StackWrite => STACK - 8,
        FaultStage::ReturnRead => STACK,
    };
    assert_eq!(fault.address(), address, "{stage:?}");
    assert_eq!(state, before, "{stage:?}");
    assert_eq!(fixture.bytes(), memory, "{stage:?}");
    let (kind, expected) = if returning {
        (ExitKind::Return, Fixture::returned(&before, target, 0xffff))
    } else {
        (ExitKind::Call, Fixture::called(&before, target))
    };
    assert_eq!(fixture.execute(&code, &mut state), Stop::Boundary(kind));
    assert_eq!(state, Fixture::boundary(expected, kind, bytes.len() as u8));
}

#[test]
fn every_reachable_call_word_recovers_before_or_after_the_actual_stack_store() {
    let mut fixture = Fixture::new(65536);
    let mut captured = 0;
    let mut unreached = 0;
    for case in [
        CallCase::direct(),
        CallCase::overlap(),
        CallCase::rip_relative(),
    ] {
        let artifact = Fixture::artifact(case.pc, &case.bytes, target());
        for offset in (0..artifact.code().len()).step_by(4) {
            let mut state = fixture.prepare(&case);
            let before = state.clone();
            let mut memory = fixture.bytes();
            let code = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    let committed = fixture.read(STACK - 8) == case.pc + case.bytes.len() as u64;
                    let expected = if committed {
                        memory[STACK as usize - 8..STACK as usize]
                            .copy_from_slice(&(case.pc + case.bytes.len() as u64).to_le_bytes());
                        Fixture::called(&before, case.target)
                    } else {
                        before
                    };
                    Fixture::recovered(&state, &expected, ExitKind::Call, case.bytes.len() as u8);
                    assert_eq!(fixture.bytes(), memory, "{} offset={offset}", case.name);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Call) => unreached += 1,
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured >= 16);
    eprintln!("x64 CALL BRK captured={captured}; unreachable_not_passed={unreached}");
}

#[test]
fn every_reachable_ret_word_recovers_one_complete_architectural_state() {
    let mut fixture = Fixture::new(65536);
    let mut captured = 0;
    let mut unreached = 0;
    for (bytes, pop) in [(vec![0xc3], 0), (vec![0xc2, 0xff, 0xff], 0xffff)] {
        let artifact = Fixture::artifact(PC, &bytes, target());
        for offset in (0..artifact.code().len()).step_by(4) {
            fixture.write(STACK, 0x7fff_9876_4321);
            let mut state = fixture.state(PC, STACK);
            let before = state.clone();
            let after = Fixture::returned(&before, 0x7fff_9876_4321, pop);
            let memory = fixture.bytes();
            let code = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "pop={pop:#x} offset={offset}"
                    );
                    let expected = if state.pc == before.pc {
                        &before
                    } else {
                        &after
                    };
                    Fixture::recovered(&state, expected, ExitKind::Return, bytes.len() as u8);
                    assert_eq!(fixture.bytes(), memory);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Return) => unreached += 1,
                other => panic!("pop={pop:#x} offset={offset}: {other:?}"),
            }
        }
    }
    assert!(captured >= 12);
    eprintln!("x64 RET BRK captured={captured}; unreachable_not_passed={unreached}");
}

#[test]
fn cross_page_stack_store_fault_preserves_the_complete_writable_prefix() {
    let mut fixture = Fixture::new(65536);
    let code = fixture.code(PC, &[0xff, 0xd0]);
    let page = fixture.memory.page_size();
    let boundary = page as u64 * 2;
    for prefix in 1..8 {
        let slot = boundary - prefix;
        fixture.write(slot, MARKER);
        let before_memory = fixture.bytes();
        let mut state = fixture.state(PC, STACK);
        state.gpr[0] = 0x4321;
        state.gpr[4] = slot + 8;
        let before = state.clone();
        fixture
            .memory
            .protect(boundary as usize, page, libc::PROT_NONE)
            .unwrap();
        let stop = fixture.execute(&code, &mut state);
        fixture
            .memory
            .protect(boundary as usize, page, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        let Stop::Fault(fault) = stop else {
            panic!("cross-page push prefix={prefix}: {stop:?}")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert!((slot..slot + 8).contains(&fault.address()));
        assert_eq!(state, before, "prefix={prefix}");
        let actual_memory = fixture.bytes();
        let changed: Vec<_> = actual_memory
            .iter()
            .zip(&before_memory)
            .enumerate()
            .filter_map(|(index, (actual, expected))| {
                (actual != expected).then_some((index, *expected, *actual))
            })
            .collect();
        assert!(
            changed.is_empty(),
            "cross-page CALL changed memory before fault: prefix={prefix} changed={changed:x?}"
        );
    }
}
