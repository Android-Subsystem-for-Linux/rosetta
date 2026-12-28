use super::*;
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
        let boundary = if self.source_fault { 0xc000 } else { 0x1_0000 };
        before.gpr[pointer] = boundary - self.width as u64;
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
        let (_, _, mut state, memory) = fixture.run_guarded_fault(
            &code,
            super::FaultCase::load(
                fault_address as usize,
                self.width,
                self.page,
                "compare-string",
            ),
            |fixture| {
                fixture.write_bytes(0, &model.memory);
                (before, model.memory.clone())
            },
        );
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
}
