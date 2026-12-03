//! 内存计数的真实读取、对齐异常与读失败后的重试。
use super::*;
use crate::runtime::tests::{
    context_faults::native::{self, Access},
    x64_fixture::guard::{FaultPage, Guard},
};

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
            let guard = Guard::new(&mut fixture.memory, SLOT as usize, protection);
            let mut snapshot = case.snapshot(&mut fixture, u64::MAX);
            guard.arm(&mut fixture.memory);
            let mut actual = snapshot.trace[0].clone();
            let stop = fixture.execute(&code, &mut actual);
            if matches!(protection, FaultPage::ReadOnly) {
                guard.restore(&mut fixture.memory, &mut snapshot.memory);
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(actual, snapshot.after);
            } else {
                let mappings = guard.mappings(&fixture.memory);
                // SAFETY: 计数地址位于夹具仍持有的受保护页；执行已停，无并发映射操作。
                let reference = unsafe {
                    native::reference(Access::Load, (fixture.memory.base() + SLOT) as *mut u8, 0)
                }
                .unwrap();
                let Stop::Fault(fault) = stop else {
                    panic!("{case:?} {protection:?}: {stop:?}");
                };
                guard.check(
                    &fault,
                    &reference,
                    SLOT,
                    16,
                    &format!("{case:?}"),
                    &mappings,
                );
                guard.restore(&mut fixture.memory, &mut snapshot.memory);
                assert_eq!(&actual, snapshot.trace.last().unwrap());
            }
            assert_eq!(fixture.bytes(), snapshot.memory);
            if !matches!(protection, FaultPage::ReadOnly) {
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
            fixture
                .memory
                .protect(SLOT as usize, 4096, libc::PROT_NONE)
                .unwrap();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("unaligned count must raise #GP");
            };
            fixture
                .memory
                .protect(SLOT as usize, 4096, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap();
            assert_eq!(
                (fault.signal(), fault.code()),
                (libc::SIGSEGV, libc::SI_KERNEL)
            );
            assert_eq!(actual, expected, "{case:?} offset={offset}");
            assert_eq!(fixture.bytes(), memory);
        }
        let mut actual = case.input(&mut fixture, 1, u64::MAX);
        actual.gpr[3] = 0x5ff0;
        fixture.write(0x5ff0, 1);
        fixture.write(0x5ff8, u64::MAX);
        let expected = case.result(&actual, 1);
        fixture
            .memory
            .protect(0x6000, 4096, libc::PROT_NONE)
            .unwrap();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected, "{case:?}");
    }
}
