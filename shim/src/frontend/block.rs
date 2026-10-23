//! 唯一的临时编译输入；普通前缀线性扫描，独占区域分析真实片段中的 CFG。
mod finish;
mod flow;
mod linear;
mod scan;

#[cfg(test)]
mod tests;

use super::{DecodeError, decode};
use crate::{
    ir::Instruction,
    source::{Isa, Source},
    target::A64Features,
};
use std::collections::{BTreeMap, BTreeSet};

/// Hosted 冷取码的工程跨度预算，不是 ISA 或通用 Compiler 输入的上限。
pub const MAX_SOURCE_BYTES: usize = 16 * 1024;

#[derive(Debug)]
pub struct Block {
    source: Source,
    entry: u64,
    instructions: Vec<Instruction>,
    deferred: Vec<u64>,
}

#[derive(Debug)]
pub enum Scan {
    Complete(Block),
    /// 实际可达但尚未取得的指令；调用者只扩取其所在页。
    More {
        pc: u64,
    },
}

impl Block {
    pub fn scan(entry: u64, source: Source, features: A64Features) -> Result<Scan, DecodeError> {
        Self::analyze(entry, source, features, false)
    }

    /// 不可读的缺边只有在真正执行时才重新取指和交付故障。
    pub fn partial(entry: u64, source: Source, features: A64Features) -> Result<Self, DecodeError> {
        match Self::analyze(entry, source, features, true)? {
            Scan::Complete(block) => Ok(block),
            Scan::More { .. } => unreachable!("partial records missing edges"),
        }
    }

    fn analyze(
        entry: u64,
        source: Source,
        features: A64Features,
        partial: bool,
    ) -> Result<Scan, DecodeError> {
        if source.isa() != Isa::A64 {
            return Err(DecodeError::Unsupported {
                isa: source.isa(),
                pc: entry,
                detail: "可达 CFG 扫描只用于 A64".into(),
            });
        }
        if !entry.is_multiple_of(4) {
            return Err(DecodeError::Invalid {
                isa: Isa::A64,
                pc: entry,
            });
        }
        let mut instructions = Vec::new();
        let mut pc = entry;
        while pc - entry < MAX_SOURCE_BYTES as u64 {
            let Some(bytes) = source.bytes_at(pc) else {
                break;
            };
            let instruction = match decode(Isa::A64, bytes, pc, features) {
                Ok(instruction) => instruction,
                Err(error) if instructions.is_empty() => return Err(error),
                Err(_) => break,
            };
            pc = instruction.next_pc();
            let opens = Scanner::opens(&instruction);
            let terminal = Scanner::terminal(&instruction);
            instructions.push(instruction);
            if opens {
                let mut scanner = Scanner::new(
                    entry,
                    source,
                    features,
                    MAX_SOURCE_BYTES,
                    partial,
                    instructions,
                );
                if let Some(pc) = scanner.run()? {
                    return Ok(Scan::More { pc });
                }
                return scanner.finish().map(Scan::Complete);
            }
            if terminal {
                break;
            }
        }
        Self::from_nodes(source, entry, instructions, Vec::new()).map(Scan::Complete)
    }

    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn entry(&self) -> u64 {
        self.entry
    }
    pub fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }
    pub fn deferred(&self) -> &[u64] {
        &self.deferred
    }
    pub fn into_parts(self) -> (Source, u64, Vec<Instruction>, Vec<u64>) {
        (self.source, self.entry, self.instructions, self.deferred)
    }
}

struct Scanner {
    entry: u64,
    source: Source,
    features: A64Features,
    budget: usize,
    partial: bool,
    nodes: BTreeMap<u64, Instruction>,
    seen: BTreeSet<(u64, bool)>,
    pending: Vec<(u64, bool)>,
    deferred: BTreeSet<u64>,
}
