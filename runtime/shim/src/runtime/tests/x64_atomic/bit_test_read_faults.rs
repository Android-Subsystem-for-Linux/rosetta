use super::*;
use crate::ir::BitTestKind;
use crate::runtime::tests::context_faults::native::{self, Access};
use bit_test::{OLD, deferred, encoding, expected};

#[test]
fn noaccess_and_eof_load_faults_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        let bytes = encoding(BitTestKind::Test, width, true, false);
        let code = fixture.code(PC, &bytes);
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            let guard = Guard::new(&mut fixture.memory, SLOT as usize, page);
            let mut before = fixture.state(PC, STACK);
            before.gpr[2] = 0;
            before.gpr[3] = SLOT;
            before.deferred = deferred();
            let mut memory = fixture.bytes();
            memory[SLOT as usize..SLOT as usize + width]
                .copy_from_slice(&OLD.to_le_bytes()[..width]);
            fixture.write_bytes(0, &memory);
            guard.arm(&mut fixture.memory);
            let maps = guard.mappings(&fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            // SAFETY: The serial fixture retains the protected source page.
            let reference = unsafe {
                native::reference(Access::Load, (fixture.memory.base() + SLOT) as *mut u8, 0)
            }
            .unwrap();
            guard.restore(&mut fixture.memory, &mut memory);
            let Stop::Fault(fault) = stop else {
                panic!("width={width} page={page:?}: {stop:?}")
            };
            guard.check(&fault, &reference, SLOT, width, "bt-load", &maps);
            assert_eq!(state, before);
            assert_eq!(fixture.bytes(), memory);
            let retry = OLD ^ 0xffff;
            memory[SLOT as usize..SLOT as usize + width]
                .copy_from_slice(&retry.to_le_bytes()[..width]);
            fixture.write_bytes(0, &memory);
            let (after, _) = expected(&before, BitTestKind::Test, retry, 0, width, bytes.len());
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn readonly_and_cross_page_reads_complete_without_a_write_probe() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        let bytes = encoding(BitTestKind::Test, width, true, false);
        let code = fixture.code(PC, &bytes);
        for slot in [SLOT as usize, 0x7000 - width + 1] {
            for protected in [0x6000usize, 0x7000] {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = 0;
                before.gpr[3] = slot as u64;
                before.deferred = deferred();
                let mut memory = fixture.bytes();
                memory[slot..slot + width].copy_from_slice(&OLD.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let (after, _) = expected(&before, BitTestKind::Test, OLD, 0, width, bytes.len());
                let mut state = before;
                let stop = fixture.execute(&code, &mut state);
                guard.restore(&mut fixture.memory, &mut memory);
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), memory);
            }
        }
    }
}
