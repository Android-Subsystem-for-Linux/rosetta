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
        self.vector_index(destination)?;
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
        let third_index = match third {
            Some(third) => {
                self.vector_index(third)?;
                third
            }
            None => 0,
        };
        self.constant(
            23,
            hash::encode_args(kind, destination, left, right_index, third_index),
        );
        self.emit_helper_call(HelperId::Hash, 0);
        Ok(())
    }
}
