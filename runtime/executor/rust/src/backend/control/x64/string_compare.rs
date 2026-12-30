//! SSE4.2 PCMP{E,I}STR{I,M}：guest 访存留在 Arena，矩阵、极性与标志提交交由冷路径 Helper。
use super::*;
use crate::helpers::{HelperId, string_compare};

impl Compiler {
    pub(in crate::backend) fn x64_string_compare(
        &mut self,
        instruction: &Instruction,
        implicit: bool,
        result: StringCompareResult,
        left: u8,
        right: VectorSource,
        control: u8,
        vex: bool,
    ) -> Result<(), CompileError> {
        self.known_flags = None;
        self.vector_index(left)?;
        let right_index = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        self.constant(
            23,
            string_compare::encode_args(implicit, result, left, right_index, control, vex),
        );
        let gpr_writes = if result == StringCompareResult::Index {
            1 << 1
        } else {
            0
        };
        self.emit_helper_call(HelperId::StringCompare, gpr_writes);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
