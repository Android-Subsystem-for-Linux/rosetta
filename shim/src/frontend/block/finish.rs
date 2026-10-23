//! 发布输入只保存实际译码指令的相邻字节 run；跳过的数据没有代码依赖。
use super::*;
use std::sync::Arc;

impl Block {
    pub(super) fn from_nodes(
        input: Source,
        entry: u64,
        instructions: Vec<Instruction>,
        deferred: Vec<u64>,
        continuations: Vec<u64>,
    ) -> Result<Self, DecodeError> {
        if instructions.is_empty() {
            return Err(DecodeError::Truncated {
                isa: input.isa(),
                pc: entry,
            });
        }
        let mut runs = Vec::<(u64, Vec<u8>)>::new();
        for instruction in &instructions {
            let bytes = input
                .bytes_at(instruction.pc)
                .and_then(|bytes| bytes.get(..usize::from(instruction.length)))
                .expect("instructions were decoded from this source");
            if let Some((start, run)) = runs.last_mut()
                && *start + run.len() as u64 == instruction.pc
            {
                run.extend_from_slice(bytes);
            } else {
                runs.push((instruction.pc, bytes.to_vec()));
            }
        }
        let source = Source::from_segments(
            input.isa(),
            runs.into_iter()
                .map(|(pc, bytes)| (pc, Arc::from(bytes)))
                .collect(),
        )
        .map_err(|error| DecodeError::Unsupported {
            isa: input.isa(),
            pc: entry,
            detail: error.to_string(),
        })?;
        Ok(Self {
            source,
            entry,
            instructions,
            deferred,
            continuations,
        })
    }
}
