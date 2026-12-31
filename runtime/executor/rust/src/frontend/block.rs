//! 唯一的临时编译输入；按真实指令入口扩 CFG，仅保留实际译码的字节。
mod finish;
mod flow;
mod linear;
mod scan;

#[cfg(test)]
mod tests;

use super::{DecodeError, decode};
use crate::{
    ir::Instruction,
    source::{Isa, Reads, Source},
    target::A64Features,
};
use std::collections::{BTreeSet, HashMap, HashSet};

/// 扫描中按 PC 查询的节点与已访问状态；键只来自本次扫描，固定种子的快速散列足够。
type Fast = foldhash::fast::FixedState;

/// Hosted 冷取码的工程跨度预算，不是 ISA 或通用 Compiler 输入的上限。
pub const MAX_SOURCE_BYTES: usize = 16 * 1024;

#[derive(Debug)]
pub struct Block {
    source: Source,
    entry: u64,
    instructions: Vec<Instruction>,
    deferred: Vec<u64>,
    /// 仅可达普通扫描已确认的区域内直接调用续点；linear 不推断调用闭包。
    continuations: Vec<u64>,
}

#[derive(Debug)]
pub enum Scan {
    Complete(Block),
    /// 首个缺失字节：A64独占路径的指令入口，或x64入口指令缺少的尾部。
    /// 调用者扩取该字节所在页，再使用同一快照重新扫描。
    More {
        pc: u64,
    },
}

impl Block {
    fn execution_entry(source: Source) -> Self {
        use crate::{
            execution::ExecutionEntry,
            ir::{ExitKind, Operation, Value},
        };
        let (kind, length) = match source
            .execution_entry()
            .expect("execution entry source")
            .entry
        {
            ExecutionEntry::Enter => (ExitKind::ExecutionEnter, 4),
            ExecutionEntry::Return => (ExitKind::ExecutionReturn, 4),
            ExecutionEntry::SyscallRestart => (ExitKind::ExecutionSyscallRestart, 4),
            ExecutionEntry::SyscallResume => (ExitKind::ExecutionSyscallResume, 4),
            ExecutionEntry::Call => (ExitKind::ExecutionCall, 4),
            ExecutionEntry::CallbackReturn => (ExitKind::ExecutionCallbackReturn, 1),
            ExecutionEntry::EnterPacked => (ExitKind::ExecutionEnterPacked, 4),
        };
        let entry = source.start();
        Self {
            source,
            entry,
            instructions: vec![Instruction {
                pc: entry,
                length,
                x64_isa: crate::ir::X64Isa::Base,
                operation: Operation::Exit {
                    kind,
                    target: Value::GuestPc(entry),
                    condition: None,
                },
            }],
            deferred: Vec::new(),
            continuations: Vec::new(),
        }
    }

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
        if source.execution_entry().is_some() {
            if entry != source.start() {
                return Err(DecodeError::Invalid {
                    isa: source.isa(),
                    pc: entry,
                });
            }
            return Ok(Scan::Complete(Self::execution_entry(source)));
        }
        if source.isa() == Isa::A64 && !entry.is_multiple_of(4) {
            return Err(DecodeError::Invalid {
                isa: Isa::A64,
                pc: entry,
            });
        }
        let mut instructions = Vec::with_capacity(32);
        let mut pc = entry;
        // A64前缀确定是否需要完整独占区域；x64没有这一契约，直接由worklist译码。
        while source.isa() == Isa::A64 && pc - entry < MAX_SOURCE_BYTES as u64 {
            let Some(bytes) = source.bytes_at(pc) else {
                break;
            };
            let instruction = match decode(Isa::A64, bytes, pc, features) {
                Ok(instruction) => instruction,
                Err(error) if instructions.is_empty() => return Err(error),
                Err(error) => Scanner::decode_failure(pc, &error),
            };
            pc = instruction.next_pc();
            let opens = Scanner::opens(&instruction);
            let terminal = Scanner::terminal(&instruction);
            instructions.push(instruction);
            if opens || terminal {
                break;
            }
        }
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
        scanner.finish().map(Scan::Complete)
    }

    pub fn source(&self) -> &Source {
        &self.source
    }
    /// 附上入口指令在编译期读取的 guest 数据，见 [`Reads`]。
    pub fn with_reads(mut self, reads: Reads) -> Self {
        self.source = self.source.with_reads(reads);
        self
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
    pub fn continuations(&self) -> &[u64] {
        &self.continuations
    }
    pub fn into_parts(self) -> (Source, u64, Vec<Instruction>, Vec<u64>, Vec<u64>) {
        (
            self.source,
            self.entry,
            self.instructions,
            self.deferred,
            self.continuations,
        )
    }
}

struct Scanner {
    entry: u64,
    source: Source,
    features: A64Features,
    budget: usize,
    partial: bool,
    /// 原前缀已开启的独占区域；不同于 worklist 中动态的 monitor 状态。
    exclusive: bool,
    /// 节点按发现次序存放，`index` 给出 PC 所在下标；大的 Instruction 只在结束时重排一次。
    nodes: Vec<Instruction>,
    index: HashMap<u64, usize, Fast>,
    seen: HashSet<(u64, bool), Fast>,
    pending: Vec<(u64, bool)>,
    deferred: BTreeSet<u64>,
    continuations: BTreeSet<u64>,
    /// 已纳入节点与独占缺边的字节范围。x64重叠入口的最后节点不一定结束最晚。
    bounds: std::ops::Range<u64>,
}
