//! 前驱的延迟标志在跨产物出口、目标提交与真实故障之间保持完整。
use super::*;

const ARITHMETIC: u64 = 0x8d5;
const COMPARED: u64 = 0x95;

struct Case {
    name: &'static str,
    bytes: &'static [u8],
    input: u64,
    output: u64,
    flags: u64,
    count: u64,
}

const CASES: &[Case] = &[
    Case {
        name: "adc",
        bytes: &[0x48, 0x83, 0xd3, 0],
        input: 41,
        output: 42,
        flags: 0,
        count: 1,
    },
    Case {
        name: "inc",
        bytes: &[0x48, 0xff, 0xc3],
        input: 0x7fff_ffff_ffff_ffff,
        output: 0x8000_0000_0000_0000,
        flags: 0x895,
        count: 1,
    },
    Case {
        name: "rol",
        bytes: &[0x48, 0xd1, 0xc3],
        input: 0x8000_0000_0000_0001,
        output: 3,
        flags: 0x895,
        count: 1,
    },
    Case {
        name: "shl",
        bytes: &[0xd3, 0xe3],
        input: 0x8000_0000,
        output: 0,
        flags: 0x845,
        count: 1,
    },
    Case {
        name: "shl-zero",
        bytes: &[0xd3, 0xe3],
        input: 0xfeed_beef_1234_5678,
        output: 0x1234_5678,
        flags: COMPARED,
        count: 0,
    },
];

impl Case {
    fn input(&self, fixture: &Fixture) -> Frame {
        let mut input = frame(Isa::X64);
        input.pc = CALLER;
        input.gpr[0] = 0;
        input.gpr[1] = self.count;
        input.gpr[3] = self.input;
        input.flags = 0x202;
        input.window_base = fixture.base();
        input
    }

    fn compared(&self, input: &Frame) -> Frame {
        let mut expected = input.clone();
        expected.pc = CALLEE;
        expected.flags = (input.flags & !ARITHMETIC) | COMPARED;
        expected
    }

    fn completed(&self, input: &Frame) -> Frame {
        let mut expected = input.clone();
        expected.pc = CALLEE + self.bytes.len() as u64;
        expected.gpr[3] = self.output;
        expected.flags = (input.flags & !ARITHMETIC) | self.flags;
        expected
    }

    fn caller_bytes() -> Vec<u8> {
        // cmp rax,1; jmp CALLEE：产生不同于入口 RFLAGS 的记录，再跨产物消费。
        let mut bytes = vec![0x48, 0x83, 0xf8, 0x01, 0xe9];
        bytes.extend(((CALLEE as i64 - (CALLER + 9) as i64) as i32).to_le_bytes());
        bytes
    }

    fn caller(fixture: &mut Fixture) -> Arc<Executable> {
        fixture.publish_x64(CALLER, &Self::caller_bytes())
    }
}

#[test]
fn chained_flag_consumers_recover_each_native_word_with_the_incoming_record() {
    let name = format!(
        "{}::chained_flag_consumers_recover_each_native_word_with_the_incoming_record",
        module_path!().rsplit("::").next().unwrap()
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = Case::caller(&mut fixture);
    let mut trapped = 0;
    let mut unreached = 0;
    for case in CASES {
        let input = case.input(&fixture);
        let before = case.compared(&input);
        let after = case.completed(&input);
        fixture.publish_x64(CALLEE, case.bytes);
        let artifact = Compiler::compile(
            Source::new(Isa::X64, CALLEE, case.bytes.to_vec()).unwrap(),
            target(),
        )
        .unwrap();
        let mut actual = input.clone();
        let stop = fixture.execute(&caller, &mut actual);
        // 低层 execute 可保留延迟表示；这里比较架构标志而非记录的存储形态。
        actual.materialize_flags().unwrap();
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!(actual, after, "{}", case.name);
        for offset in (0..artifact.code().len()).step_by(4) {
            fixture.install(artifact.with_trap(offset));
            let mut actual = input.clone();
            let stop = fixture.execute(&caller, &mut actual);
            actual.materialize_flags().unwrap();
            match stop {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    let expected = if actual.pc == before.pc {
                        &before
                    } else {
                        &after
                    };
                    assert_eq!(&actual, expected, "{} offset={offset}", case.name);
                    trapped += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(actual, after, "{} offset={offset}", case.name);
                    unreached += 1;
                }
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    eprintln!("x64 chained flag BRK: captured={trapped}; unreachable_not_passed={unreached}");
    assert!(trapped > 0);
    drop(fixture);
    Fixture::complete();
}

#[test]
fn a_chained_memory_alu_fault_keeps_the_predecessors_flags() {
    let name = format!(
        "{}::a_chained_memory_alu_fault_keeps_the_predecessors_flags",
        module_path!().rsplit("::").next().unwrap()
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = Case::caller(&mut fixture);
    fixture.publish_x64(CALLEE, &[0x48, 0x83, 0x07, 1]); // add qword [rdi],1
    let data = 0x7fff_ffff_ffff_ffffu64.to_le_bytes();
    assert_eq!(
        rustix::io::pwrite(&fixture.file, &data, LAST).unwrap(),
        data.len()
    );
    let mut input = CASES[0].input(&fixture);
    input.gpr[7] = LAST;
    let expected = CASES[0].compared(&input);
    let mut actual = input;
    let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
        panic!("read-only destination must fault")
    };
    actual.materialize_flags().unwrap();
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), LAST);
    assert_eq!(actual, expected);
    let mut unchanged = [0; 8];
    assert_eq!(
        rustix::io::pread(&fixture.file, &mut unchanged, LAST).unwrap(),
        unchanged.len()
    );
    assert_eq!(unchanged, data);
    drop(fixture);
    Fixture::complete();
}

#[test]
fn every_x64_exit_word_recovers_the_predecessors_flags() {
    use crate::recovery::Pc;
    let name = format!(
        "{}::every_x64_exit_word_recovers_the_predecessors_flags",
        module_path!().rsplit("::").next().unwrap()
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let _caller = Case::caller(&mut fixture);
    fixture.publish_x64(CALLEE, &[0x90]);
    let input = CASES[0].input(&fixture);
    let expected = CASES[0].compared(&input);
    let artifact = Compiler::compile(
        Source::new(Isa::X64, CALLER, Case::caller_bytes()).unwrap(),
        target(),
    )
    .unwrap();
    let mut captured = 0;
    let mut unreached = 0;
    for point in artifact
        .state_points()
        .iter()
        .filter(|p| p.pc == Pc::TargetConstant(CALLEE))
    {
        for offset in (point.start..point.end).step_by(4) {
            let trapped = fixture.install(artifact.with_trap(offset as usize));
            let mut actual = input.clone();
            let stop = fixture.execute(&trapped, &mut actual);
            actual.materialize_flags().unwrap();
            match stop {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                    assert_eq!(actual, expected, "offset={offset}");
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    let mut after = expected.clone();
                    after.pc += 1;
                    assert_eq!(actual, after, "offset={offset}");
                    unreached += 1;
                }
                other => panic!("offset={offset}: {other:?}"),
            }
        }
    }
    eprintln!("x64 exit flag BRK: captured={captured}; unreachable_not_passed={unreached}");
    // 出口不再发布延迟记录：常数 `B` 出口槽单字须从寄存器中的记录恢复。
    assert_eq!(captured, 1);
    drop(fixture);
    Fixture::complete();
}
