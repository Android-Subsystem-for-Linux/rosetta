//! 段基址后的真实跨页故障，保留已提交迭代并从剩余计数续跑。
use super::*;
use crate::runtime::tests::x64_fixture::guard::{FaultCase, FaultPage};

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
    let base = case.prepare(&mut fixture, 3).0.tls[case.segment as usize] as usize;
    let guard_page = 0x1_0000usize;
    let fault_rsi = (guard_page - base) as u64;
    let start_rsi = fault_rsi - 16;
    let value = if case.segment == Tls::Fs { DATA } else { !DATA };
    let label = format!("{case:?} {fault:?}");
    let (_, before, mut actual, mut memory) = fixture.run_guarded_fault(
        &code,
        FaultCase::load(guard_page, 1, fault, &label),
        |fixture| {
            let (mut before, mut memory) = case.prepare(fixture, 3);
            before.gpr[6] = (before.gpr[6] & !0xffff_ffff) | start_rsi;
            for offset in [guard_page - 16, guard_page - 8, guard_page] {
                memory[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
            }
            if case.kind == Kind::Move {
                memory[DST as usize..DST as usize + 24].fill(0);
            }
            fixture.write_bytes(0, &memory);
            (before, memory)
        },
    );
    let mut expected = before;
    expected.gpr[1] = 1;
    expected.gpr[6] = fault_rsi;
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
    assert_eq!(actual, expected, "{label}");
    assert_eq!(fixture.bytes(), memory);
    fixture.write(guard_page as u64, value);
    memory[guard_page..guard_page + 8].copy_from_slice(&value.to_le_bytes());
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.gpr[1] = 0;
    expected.gpr[6] = fault_rsi + 8;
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
    assert_eq!(actual, expected, "resumed {label}");
    assert_eq!(fixture.bytes(), memory);
}
