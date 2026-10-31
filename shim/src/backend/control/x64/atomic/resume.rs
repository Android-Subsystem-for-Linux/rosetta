//! 仅为排他单指令与其续点保存可重入入口，不为每条普通指令建立入口表。
use super::*;

pub(in crate::backend) struct AtomicResume {
    body: DynamicLabel,
    entry: DynamicLabel,
    carry: Option<Binary>,
}

impl Compiler {
    pub(in crate::backend) fn needs_atomic_exclusion(operation: &Operation) -> bool {
        match operation {
            Operation::X64Xadd {
                destination: Operand::Memory(_),
                width,
                ..
            }
            | Operation::X64Cmpxchg {
                destination: Operand::Memory(_),
                width,
                ..
            }
            | Operation::X64Xchg {
                destination: Operand::Memory(_),
                width,
                ..
            }
            | Operation::X64LockedBinary { width, .. }
            | Operation::X64LockedCarry { width, .. }
            | Operation::X64LockedUnary { width, .. } => *width != Width::Byte,
            Operation::X64BitTest {
                destination: Operand::Memory(_),
                kind,
                ..
            } => *kind != BitTestKind::Test,
            Operation::X64Cmpxchg8b { .. } => true,
            _ => false,
        }
    }

    pub(in crate::backend) fn atomic_resume_at(&mut self, pc: u64, carry: Option<Binary>) {
        if self.atomic_resumes.contains_key(&pc) {
            return;
        }
        let body = self.code.new_dynamic_label();
        let entry = self.code.new_dynamic_label();
        self.code.dynamic_label(body);
        self.atomic_resumes
            .insert(pc, AtomicResume { body, entry, carry });
    }

    pub(in crate::backend) fn finish_atomic_resumes(&mut self) -> Result<(), CompileError> {
        let entries: Vec<_> = self
            .atomic_resumes
            .iter()
            .map(|(&pc, resume)| (pc, resume.body, resume.entry, resume.carry))
            .collect();
        for (pc, body, entry, carry) in entries {
            self.checkpoint(Pc::Guest(pc), 0, false);
            self.code.dynamic_label(entry);
            self.code.push_u32(0xd503_24df); // BTI jc，与正常原生入口使用同一契约。
            if let Some(kind @ (Binary::Add | Binary::Sub)) = carry {
                // 热入口可能只用此前NZCV的C位；冷重入从原延迟记录重算CF，
                // 不物化/改写Frame，避免未提交故障改变调用方的完整现场。
                self.known_flags = None;
                self.known_preserved_carry = false;
                self.x64_capture_carry()?;
                dynasm!(self.code; .arch aarch64; mov x16, x26);
                if kind == Binary::Sub {
                    dynasm!(self.code; .arch aarch64; eor x16, x16, 1);
                }
                dynasm!(self.code; .arch aarch64; lsl x16, x16, 29);
                self.code.push_u32(0xd51b_4210); // MSR NZCV,X16.
            }
            dynasm!(self.code; .arch aarch64; b =>body);
        }
        Ok(())
    }

    pub(in crate::backend) fn atomic_resume_offsets(
        &self,
    ) -> Result<Vec<(u64, u32)>, CompileError> {
        self.atomic_resumes
            .iter()
            .map(|(&pc, resume)| {
                self.code
                    .labels()
                    .resolve_dynamic(resume.entry)
                    .map(|offset| (pc, offset.0 as u32))
                    .map_err(|error| CompileError::Relocation(error.to_string()))
            })
            .collect()
    }
}
