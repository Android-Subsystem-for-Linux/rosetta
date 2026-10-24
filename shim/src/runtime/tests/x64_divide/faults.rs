use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

const SLOT: usize = 0x5000;

fn encoding(kind: DivideKind, width: usize) -> Vec<u8> {
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    bytes.extend([
        if width == 1 { 0xf6 } else { 0xf7 },
        if kind == DivideKind::Unsigned {
            0x31
        } else {
            0x39
        },
    ]);
    bytes
}

#[test]
fn memory_divisor_faults_preserve_dividend_destinations_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width);
            let code = fixture.code(PC, &bytes);
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let guard = Guard::new(&mut fixture.memory, SLOT, page);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = 10;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = 0;
                before.flags = 0xed7;
                let mut memory = fixture.bytes();
                memory[SLOT..SLOT + width].copy_from_slice(&3u64.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                // SAFETY: The protected divisor remains owned by the serial fixture.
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
                    panic!("{kind:?} width={width}: {stop:?}")
                };
                guard.check(
                    &fault,
                    &reference,
                    SLOT as u64,
                    width,
                    "divisor-load",
                    &maps,
                );
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory);
                memory[SLOT..SLOT + width].copy_from_slice(&3u64.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                let result = divide(kind, width, 10, 0, 3).unwrap();
                let mut after = before;
                apply_division(&mut after, &result, width);
                after = finish(after, bytes.len());
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), memory);
            }
        }
    }
}
