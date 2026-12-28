//! 内存计数的真实读取、对齐异常与读失败后的重试。
use super::*;

#[test]
fn read_faults_keep_live_destination_and_flags_then_retry_fresh_count() {
    for case in Case::probes()
        .into_iter()
        .filter(|case| matches!(case.count, Count::Memory))
    {
        for protection in [
            FaultPage::ReadOnly,
            FaultPage::NoAccess,
            FaultPage::EndOfFile,
        ] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.code(PC, &case.program());
            if matches!(protection, FaultPage::ReadOnly) {
                let page = fixture.memory.page_size();
                let guard =
                    Guard::new(&mut fixture.memory, SLOT as usize & !(page - 1), protection);
                let mut snapshot = case.snapshot(&mut fixture, u64::MAX);
                guard.arm(&mut fixture.memory);
                let mut actual = snapshot.trace[0].clone();
                let stop = fixture.execute(&code, &mut actual);
                guard.restore(&mut fixture.memory, &mut snapshot.memory);
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(actual, snapshot.after);
                assert_eq!(fixture.bytes(), snapshot.memory);
                continue;
            }
            let label = format!("{case:?}");
            let mut ready = None;
            let (_, _, mut actual, memory) = fixture.run_guarded_fault(
                &code,
                FaultCase::load(SLOT as usize, 16, protection, &label),
                |fixture| {
                    let snapshot = case.snapshot(fixture, u64::MAX);
                    ready = snapshot.trace.last().cloned();
                    (snapshot.trace[0].clone(), snapshot.memory)
                },
            );
            assert_eq!(actual, ready.unwrap());
            assert_eq!(fixture.bytes(), memory);
            fixture.write(SLOT, 1);
            let memory = fixture.bytes();
            let expected = case.result(&actual, 1);
            let resume = fixture.code(actual.pc, &case.bytes());
            assert_eq!(
                fixture.execute(&resume, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual, expected);
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn memory_count_requires_alignment_before_reading_and_stops_at_the_operand_end() {
    for case in Case::probes()
        .into_iter()
        .filter(|case| matches!(case.count, Count::Memory))
    {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, &case.bytes());
        for offset in 1..16 {
            let mut actual = case.input(&mut fixture, 1, u64::MAX);
            actual.gpr[3] += offset;
            let mut expected = actual.clone();
            expected.exit = ExitKind::X64GeneralProtection.encode(case.bytes().len() as u8);
            let memory = fixture.bytes();
            let page = fixture.memory.page_size();
            let guard_page = SLOT as usize & !(page - 1);
            fixture
                .memory
                .protect(guard_page, page, libc::PROT_NONE)
                .unwrap();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("unaligned count must raise #GP");
            };
            fixture
                .memory
                .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap();
            assert_eq!(
                (fault.signal(), fault.code()),
                (libc::SIGSEGV, libc::SI_KERNEL)
            );
            assert_eq!(actual, expected, "{case:?} offset={offset}");
            assert_eq!(fixture.bytes(), memory);
        }
        let page = fixture.memory.page_size();
        let guard_page = 0x8000usize;
        let tail = (guard_page - 16) as u64;
        let mut actual = case.input(&mut fixture, 1, u64::MAX);
        actual.gpr[3] = tail;
        fixture.write(tail, 1);
        fixture.write(tail + 8, u64::MAX);
        let expected = case.result(&actual, 1);
        fixture
            .memory
            .protect(guard_page, page, libc::PROT_NONE)
            .unwrap();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected, "{case:?}");
    }
}
