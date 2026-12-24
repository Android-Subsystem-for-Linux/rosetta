//! SHA1/SHA256：guest 访存留在 Arena，标量轮函数与消息调度交由冷路径 Helper。
use super::*;
use crate::helpers::{HelperId, hash};

impl Compiler {
    pub(super) fn vector_hash(
        &mut self,
        instruction: &Instruction,
        kind: VectorHash,
        destination: u8,
        left: u8,
        right: VectorSource,
        third: Option<u8>,
    ) -> Result<(), CompileError> {
        let Some(right_index) =
            self.load_vector_source(instruction, right, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        let third_index = third.unwrap_or(0);
        self.constant(
            23,
            hash::encode_args(kind, destination, left, right_index, third_index),
        );
        self.emit_helper_call(HelperId::Hash, 0);
        Ok(())
    }
}
