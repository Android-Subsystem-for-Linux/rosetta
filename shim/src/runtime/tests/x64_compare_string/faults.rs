use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use model::Model;

fn expected(before: &Frame, model: &Model, pc: u64, exit: u64) -> Frame {
    let mut after = before.clone();
    after.gpr[0] = model.rax;
    after.gpr[1] = model.rcx;
    after.gpr[6] = model.rsi;
    after.gpr[7] = model.rdi;
    after.flags = model.flags;
    after.deferred = [0; 4];
    after.pc = pc;
    after.exit = exit;
    after
}

#[test]
fn second_compare_faults_restore_instruction_entry_flags_and_allow_retry() {
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for width in [1, 2, 4, 8] {
            for source_fault in [false, true] {
                if kind == CompareStringKind::Scan && source_fault {
                    continue;
                }
                for repeat in [CompareRepeat::Equal, CompareRepeat::NotEqual] {
                    for entry in [Entry::Materialized, Entry::Deferred, Entry::Prefix] {
                        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                            FaultCase {
                                kind,
                                width,
                                source_fault,
                                repeat,
                                entry,
                                page,
                            }
                            .check();
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn noncanonical_compare_addresses_restore_flags_after_a_real_prefix() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for repeat in [CompareRepeat::Equal, CompareRepeat::NotEqual] {
            let instruction = encoding(kind, 1, Some(repeat), false);
            let mut bytes = vec![0x4d, 0x01, 0xe3]; // ADD R11,R12.
            bytes.extend(&instruction);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[1] = 3;
            before.gpr[6] = SRC;
            before.gpr[7] = 0x8000_0000_0000;
            before.gpr[11] = u64::MAX;
            before.gpr[12] = 1;
            before.flags = 0x202;
            let mut expected = before.clone();
            expected.gpr[11] = 0;
            expected.pc = PC + 3;
            expected.flags = 0x257;
            expected.exit = ExitKind::X64GeneralProtection.encode(instruction.len() as u8);
            let mut state = before;
            let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
                panic!("{kind:?} {repeat:?}: noncanonical address did not fault")
            };
            assert_eq!(fault.signal(), libc::SIGSEGV);
            assert_eq!(fault.code(), libc::SI_KERNEL);
            assert_eq!(state, expected);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Materialized,
    Deferred,
    Prefix,
}

#[derive(Clone, Copy, Debug)]
struct FaultCase {
    kind: CompareStringKind,
    width: usize,
    source_fault: bool,
    repeat: CompareRepeat,
    entry: Entry,
    page: FaultPage,
}

impl FaultCase {
    fn prepare(self, fixture: &Fixture) -> (Frame, Frame, Model, Vec<u8>) {
        let (mut before, mut model) = values::initial_for_test(
            fixture,
            self.kind,
            self.width,
            Some(self.repeat),
            false,
            false,
            3,
        );
        let pointer = if self.source_fault { 6 } else { 7 };
        before.gpr[pointer] += 0x1000 - self.width as u64;
        model.rsi = before.gpr[6];
        model.rdi = before.gpr[7];
        let sequence_base = before.gpr[pointer] as usize;
        let values = if self.repeat == CompareRepeat::Equal {
            [1u64, 1, 0, 1]
        } else {
            [2, 2, 1, 1]
        };
        for (index, value) in values.into_iter().enumerate() {
            let address = sequence_base + index * self.width;
            model.memory[address..address + self.width]
                .copy_from_slice(&value.to_le_bytes()[..self.width]);
        }
        let mut bytes = Vec::new();
        let mut entry = before.clone();
        match self.entry {
            Entry::Materialized => {}
            Entry::Deferred => {
                before.deferred = [
                    255,
                    1,
                    0,
                    crate::ir::Binary::Add.flag_tag(crate::ir::Width::Byte),
                ];
                entry.flags = (before.flags & !0x8d5) | 0x55;
            }
            Entry::Prefix => {
                before.gpr[11] = u64::MAX;
                before.gpr[12] = 1;
                entry.gpr[11] = 0;
                entry.gpr[12] = 1;
                entry.flags = (before.flags & !0x8d5) | 0x55;
                bytes.extend([0x4d, 0x01, 0xe3]); // ADD R11,R12.
            }
        }
        entry.pc += bytes.len() as u64;
        entry.deferred = [0; 4];
        model.flags = entry.flags;
        bytes.extend(encoding(self.kind, self.width, Some(self.repeat), false));
        (before, entry, model, bytes)
    }

    fn check(self) {
        let mut fixture = Fixture::new(CAPACITY);
        let (before, entry, model, bytes) = self.prepare(&fixture);
        let code = fixture.code(PC, &bytes);
        let completed = model::run(
            self.kind,
            self.width,
            Some(self.repeat),
            false,
            false,
            Some(1),
            model.clone(),
        );
        let final_model = model::run(
            self.kind,
            self.width,
            Some(self.repeat),
            false,
            false,
            None,
            model.clone(),
        );
        let fault_address = if self.source_fault {
            completed.rsi
        } else {
            completed.rdi
        };
        let mut memory = model.memory.clone();
        let mut state = before;
        self.fault(&mut fixture, &code, &mut state, &mut memory, fault_address);
        let mut prefix = expected(&entry, &completed, entry.pc, state.exit);
        prefix.flags = entry.flags;
        assert_eq!(state, prefix, "{self:?}");
        assert_eq!(fixture.bytes(), memory);
        fixture.write_bytes(0, &completed.memory);
        let retry = fixture.code(entry.pc, &bytes[(entry.pc - PC) as usize..]);
        let after = expected(&entry, &final_model, PC + bytes.len() as u64, state.exit);
        assert_eq!(
            fixture.execute(&retry, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after, "{self:?}");
        assert_eq!(fixture.bytes(), final_model.memory);
    }

    fn fault(
        self,
        fixture: &mut Fixture,
        code: &Executable,
        state: &mut Frame,
        memory: &mut [u8],
        address: u64,
    ) {
        let guard = Guard::new(&mut fixture.memory, (address as usize) & !0xfff, self.page);
        fixture.write_bytes(0, memory);
        guard.arm(&mut fixture.memory);
        let maps = guard.mappings(&fixture.memory);
        let stop = fixture.execute(code, state);
        // SAFETY: 故障页仍由串行夹具持有，参照访问与 guest 使用同一映射。
        let reference = unsafe {
            native::reference(
                Access::Load,
                (fixture.memory.base() + address) as *mut u8,
                0,
            )
        }
        .unwrap();
        guard.restore(&mut fixture.memory, memory);
        let Stop::Fault(fault) = stop else {
            panic!("{self:?}: {stop:?}")
        };
        guard.check(
            &fault,
            &reference,
            address,
            self.width,
            "compare-string",
            &maps,
        );
    }
}
