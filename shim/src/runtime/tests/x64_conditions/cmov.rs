//! 前序指令已修改寄存器和标志时，CMOV 的读取与提交仍使用当前现场。
mod notification;

use super::*;

#[derive(Clone, Copy)]
struct Scenario {
    carry: bool,
    inverted: bool,
    width: usize,
    memory: bool,
}

struct States {
    initial: Frame,
    before: Frame,
    after: Frame,
    memory: Vec<u8>,
}

impl Scenario {
    fn all() -> Vec<Self> {
        let mut cases = Vec::new();
        for carry in [false, true] {
            for inverted in [false, true] {
                for width in [2, 4, 8] {
                    for memory in [false, true] {
                        cases.push(Self {
                            carry,
                            inverted,
                            width,
                            memory,
                        });
                    }
                }
            }
        }
        cases
    }

    fn name(self) -> String {
        format!(
            "{}-{}-{}-{}",
            if self.carry { "adc" } else { "add" },
            if self.inverted { "false" } else { "true" },
            self.width,
            if self.memory { "memory" } else { "register" }
        )
    }

    fn bytes(self) -> Vec<u8> {
        // ADD/ADC AL, BL；CMOVO/NO DX/EDX/RDX, CX/ECX/RCX 或 [RCX]。
        let mut bytes = vec![if self.carry { 0x10 } else { 0x00 }, 0xd8];
        if self.width == 2 {
            bytes.push(0x66);
        }
        if self.width == 8 {
            bytes.push(0x48);
        }
        bytes.extend([
            0x0f,
            if self.inverted { 0x41 } else { 0x40 },
            if self.memory { 0x11 } else { 0xd1 },
        ]);
        bytes
    }

    fn prepare(self, fixture: &mut Fixture) -> States {
        let mut initial = fixture.state(PC, STACK);
        initial.gpr[0] = (DATA & !255) | 0x7f;
        initial.gpr[1] = if self.memory { 0x4000 } else { SOURCE };
        initial.gpr[2] = DATA;
        initial.gpr[3] = u64::from(!self.carry);
        initial.flags = 0x202 | u64::from(self.carry);
        fixture.write(0x4000, SOURCE);
        let mut before = initial.clone();
        before.pc += 2;
        before.gpr[0] = (DATA & !255) | 0x80;
        // 0x7f + 1 = 0x80：OF、SF、AF 置位，CF、ZF、PF 清零。
        before.flags = 0xa92;
        let mut after = before.clone();
        let value = if self.inverted { DATA } else { SOURCE };
        if self.width == 4 {
            after.gpr[2] = u64::from(value as u32);
        } else {
            write_width(&mut after, 2, value, self.width);
        }
        after = finish(after, self.bytes().len());
        States {
            initial,
            before,
            after,
            memory: fixture.bytes(),
        }
    }
}

impl States {
    fn check(&self, actual: &Frame, details: &str) {
        let expected = if actual.pc == self.initial.pc {
            &self.initial
        } else if actual.pc == self.before.pc {
            &self.before
        } else {
            assert_eq!(actual.pc, self.after.pc, "{details}");
            &self.after
        };
        recovered(actual, expected, details);
    }
}

#[test]
fn every_cmov_word_recovers_prior_writes_and_the_loaded_result() {
    let mut captured = 0;
    let mut committed_loads = 0;
    for case in Scenario::all() {
        let mut fixture = Fixture::new(CAPACITY);
        let artifact = Fixture::artifact(PC, &case.bytes(), Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let states = case.prepare(&mut fixture);
            let mut actual = states.initial.clone();
            let code = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name()
                    );
                    states.check(&actual, &format!("{} offset={offset}", case.name()));
                    captured += 1;
                    if case.memory && actual.pc == states.after.pc {
                        committed_loads += 1;
                    }
                }
                Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual, states.after),
                other => panic!("{} offset={offset}: {other:?}", case.name()),
            }
            assert_eq!(fixture.bytes(), states.memory);
        }
    }
    assert!(captured > 0 && committed_loads > 0);
    eprintln!("CMOV full sequence BRK: captured={captured} completed-memory={committed_loads}");
}

#[test]
fn cmov_fault_restores_the_current_instruction_not_the_entry_frame() {
    for case in Scenario::all().into_iter().filter(|case| case.memory) {
        for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.code(PC, &case.bytes());
            let guard = Guard::new(&mut fixture.memory, 0x4000, kind);
            let mut states = case.prepare(&mut fixture);
            guard.arm(&mut fixture.memory);
            let mut actual = states.initial.clone();
            let stop = fixture.execute(&code, &mut actual);
            guard.restore(&mut fixture.memory, &mut states.memory);
            let Stop::Fault(fault) = stop else {
                panic!("{} {kind:?}: {stop:?}", case.name())
            };
            assert_eq!(
                fault.signal(),
                if matches!(kind, FaultPage::EndOfFile) {
                    libc::SIGBUS
                } else {
                    libc::SIGSEGV
                }
            );
            assert_eq!(fault.address(), 0x4000);
            assert_eq!(actual, states.before, "{} {kind:?}", case.name());
            assert_eq!(fixture.bytes(), states.memory);
        }
    }
}
