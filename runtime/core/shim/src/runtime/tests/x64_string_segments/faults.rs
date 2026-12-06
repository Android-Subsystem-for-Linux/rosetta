//! 段基址后的真实跨页故障，保留已提交迭代并从剩余计数续跑。
use super::*;
use crate::runtime::tests::x64_fixture::guard::{FaultPage, Guard};

#[test]
fn source_fault_after_two_iterations_keeps_offsets_and_can_resume() {
    for kind in [Kind::Move, Kind::Load, Kind::Compare] {
        for segment in [Tls::Fs, Tls::Gs] {
            for address32 in [false, true] {
                for fault in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let case = Case {
                        kind,
                        segment,
                        width: 8,
                        repeat: true,
                        address32,
                        backward: false,
                    };
                    check(case, fault);
                }
            }
        }
    }
}

fn check(case: Case, fault: FaultPage) {
    let mut fixture = Fixture::new(128 * 1024);
    let bytes = case.bytes();
    let code = fixture.code(PC, &bytes);
    let (mut before, mut memory) = case.prepare(&mut fixture, 3);
    let base = before.tls[case.segment as usize] as usize;
    let guard = Guard::new(&mut fixture.memory, base + 0x1000, fault);
    before.gpr[6] = (before.gpr[6] & !0xffff_ffff) | 0xff0;
    let value = if case.segment == Tls::Fs { DATA } else { !DATA };
    for offset in [base + 0xff0, base + 0xff8, base + 0x1000] {
        memory[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    if case.kind == Kind::Move {
        memory[DST as usize..DST as usize + 24].fill(0);
    }
    fixture.write_bytes(0, &memory);
    guard.arm(&mut fixture.memory);
    let mut actual = before.clone();
    let stop = fixture.execute(&code, &mut actual);
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(observed) = stop else {
        panic!("{case:?} {fault:?}: {stop:?}")
    };
    assert_eq!(
        observed.signal(),
        if matches!(fault, FaultPage::EndOfFile) {
            libc::SIGBUS
        } else {
            libc::SIGSEGV
        }
    );
    assert_eq!(observed.address(), base as u64 + 0x1000);
    assert!(observed.native_pc.is_some());
    let mut expected = before;
    expected.gpr[1] = 1;
    expected.gpr[6] = 0x1000;
    if case.kind == Kind::Load {
        expected.gpr[0] = value;
    } else {
        expected.gpr[7] = DST + 16;
    }
    if case.kind == Kind::Move {
        for offset in [DST as usize, DST as usize + 8] {
            memory[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
    }
    assert_eq!(actual, expected, "{case:?} {fault:?}");
    assert_eq!(fixture.bytes(), memory);
    fixture.write(base as u64 + 0x1000, value);
    memory[base + 0x1000..base + 0x1008].copy_from_slice(&value.to_le_bytes());
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.gpr[1] = 0;
    expected.gpr[6] = 0x1008;
    if case.kind != Kind::Load {
        expected.gpr[7] = DST + 24;
    }
    if case.kind == Kind::Compare {
        expected.flags = (expected.flags & !0x8d5) | 0x44;
    }
    if case.kind == Kind::Move {
        memory[DST as usize + 16..DST as usize + 24].copy_from_slice(&value.to_le_bytes());
    }
    expected.pc = PC + bytes.len() as u64;
    expected.exit = ExitKind::Fallthrough.encode(0);
    assert_eq!(actual, expected, "resumed {case:?} {fault:?}");
    assert_eq!(fixture.bytes(), memory);
}
