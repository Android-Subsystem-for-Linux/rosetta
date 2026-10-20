//! 共享 A64 后端：编译驱动和恢复布局登记，具体发射按职责分模块。
#![forbid(unsafe_code)]

mod a64;
mod arithmetic;
mod artifact;
mod control;
mod emit;
mod memory;
mod registers;

pub use artifact::{Artifact, StatePoint};

use crate::{
    frontend::{self, DecodeError},
    ir::*,
    recovery::{Layout, Pc},
    source::{Isa, Source},
    state::Frame,
    target::Target,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("不合法的共享操作寄存器")]
    Register,
    #[error("当前后端尚未实现此操作: {0}")]
    Unsupported(&'static str),
    #[error("发射重定位失败: {0}")]
    Relocation(String),
}

pub struct Compiler {
    code: VecAssembler<Aarch64Relocation>,
    labels: BTreeMap<u64, DynamicLabel>,
    points: Vec<StatePoint>,
    isa: Isa,
    stop: DynamicLabel,
    known_flags: Option<Binary>,
    layouts: HashMap<Layout, u32>,
    active_pc: Pc,
    active_layout: u32,
    active_memory: bool,
    active_start: u32,
    sp_aligned: bool,
    sp_faults: Vec<(DynamicLabel, u64, u8)>,
}

impl Compiler {
    /// 由源码、依赖、目标及编译条件共同决定；不含进程地址或运行帧。
    pub const FINGERPRINT: &str = env!("SHIM_COMPILER_FINGERPRINT");

    pub fn compile(source: Source, target: Target) -> Result<Artifact, CompileError> {
        if target.guest_a64().dit() {
            return Err(CompileError::Unsupported("guest DIT execution"));
        }
        let mut instructions = Vec::new();
        let mut offset = 0usize;
        while offset < source.bytes().len() {
            let instruction = frontend::decode(
                source.isa(),
                &source.bytes()[offset..],
                source.start() + offset as u64,
            )?;
            offset += usize::from(instruction.length);
            instructions.push(instruction);
        }
        let mut code = VecAssembler::new(0);
        let stop = code.new_dynamic_label();
        let targets: BTreeSet<_> = instructions
            .iter()
            .filter_map(|instruction| match instruction.operation {
                Operation::Exit {
                    kind: ExitKind::Jump,
                    target: Value::Immediate(target),
                    ..
                } if instructions
                    .binary_search_by_key(&target, |instruction| instruction.pc)
                    .is_ok() =>
                {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        let labels = targets
            .into_iter()
            .map(|pc| (pc, code.new_dynamic_label()))
            .collect();
        let mut compiler = Self {
            code,
            labels,
            points: Vec::new(),
            isa: source.isa(),
            stop,
            known_flags: None,
            layouts: HashMap::from([(Layout::default(), 0)]),
            active_pc: Pc::Guest(source.start()),
            active_layout: 0,
            active_memory: false,
            active_start: 0,
            sp_aligned: false,
            sp_faults: Vec::new(),
        };
        for instruction in &instructions {
            // 只为真实块内分支目标创建标签，不为每条普通指令建树节点。
            if let Some(label) = compiler.labels.get(&instruction.pc).copied() {
                compiler.code.dynamic_label(label);
                compiler.known_flags = None;
                compiler.sp_aligned = false;
            }
            compiler.checkpoint(Pc::Guest(instruction.pc), 0, false);
            compiler.emit(instruction)?;
        }
        compiler.checkpoint(Pc::Guest(source.end()), 0, false);
        compiler.exit(ExitKind::Fallthrough, Value::Immediate(source.end()), 0)?;
        for (label, pc, length) in std::mem::take(&mut compiler.sp_faults) {
            compiler.checkpoint(Pc::Guest(pc), 0, false);
            compiler.code.dynamic_label(label);
            compiler.exit(ExitKind::StackAlignment, Value::Immediate(pc), length)?;
        }
        compiler.checkpoint(Pc::Exit, 0, false);
        compiler.code.dynamic_label(stop);
        let entry = Frame::ENTRY;
        // 原生返回地址在 Frame，不从 guest LR 或地址高位猜测。
        dynasm!(compiler.code; .arch aarch64; ldr x17, [x28, entry]; br x17);
        compiler.flush();
        let mut layouts: Vec<_> = compiler.layouts.into_iter().collect();
        layouts.sort_unstable_by_key(|(_, index)| *index);
        let layouts = layouts.into_iter().map(|(layout, _)| layout).collect();
        let code = compiler
            .code
            .finalize()
            .map_err(|e| CompileError::Relocation(e.to_string()))?;
        Ok(Artifact {
            source,
            target,
            code,
            points: compiler.points,
            instruction_count: instructions.len(),
            layouts,
        })
    }

    fn offset(&self) -> u32 {
        self.code.offset().0 as u32
    }

    fn flush(&mut self) {
        let end = self.offset();
        if end > self.active_start {
            self.points.push(StatePoint {
                start: self.active_start,
                end,
                pc: self.active_pc,
                layout: self.active_layout,
                memory: self.active_memory,
            });
        }
        self.active_start = end;
    }

    fn checkpoint(&mut self, pc: Pc, layout: u32, memory: bool) {
        if self.active_pc == pc && self.active_layout == layout && self.active_memory == memory {
            return;
        }
        self.flush();
        self.active_pc = pc;
        self.active_layout = layout;
        self.active_memory = memory;
    }

    fn layout(&mut self, layout: Layout) -> u32 {
        let next = self.layouts.len() as u32;
        *self.layouts.entry(layout).or_insert(next)
    }
}
