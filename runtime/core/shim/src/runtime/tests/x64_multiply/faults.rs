use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use recovery::{SLOT, cases, prepare, prepare_source};

#[test]
fn memory_source_faults_preserve_all_destinations_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in cases().into_iter().filter(|case| case.memory) {
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            let code = fixture.code(PC, case.bytes);
            let guard = Guard::new(&mut fixture.memory, SLOT, page);
            let (before, _, mut memory) = prepare(&mut fixture, &case);
            guard.arm(&mut fixture.memory);
            let maps = guard.mappings(&fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            // SAFETY: The protected source remains owned by the serial fixture.
            let reference = unsafe {
                native::reference(
                    Access::Load,
                    (fixture.memory.base() + SLOT as u64) as *mut u8,
                    0,
                )
            }
            .unwrap();
            guard.restore(&mut fixture.memory, &mut memory);
            let Stop::Fault(fault) = stop else {
                panic!("{}: {stop:?}", case.name)
            };
            guard.check(
                &fault,
                &reference,
                SLOT as u64,
                case.width,
                case.name,
                &maps,
            );
            assert_eq!(state, before, "{}", case.name);
            assert_eq!(fixture.bytes(), memory, "{}", case.name);
            let (_, after, memory) = prepare_source(&mut fixture, &case, DATA ^ 0xffff);
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{}",
                case.name
            );
            assert_eq!(state, after, "{}", case.name);
            assert_eq!(fixture.bytes(), memory, "{}", case.name);
        }
    }
}
