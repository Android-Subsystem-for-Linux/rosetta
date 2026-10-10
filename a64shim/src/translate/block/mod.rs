//! 基本块编译。访存只替换地址基址;写回、PC、SP 和传给 syscall 的值
//! 保持逻辑地址。编译阶段的寄存器计划与故障回译使用同一份映射。
#![forbid(unsafe_code)]

use super::*;
use crate::{
    abi::{GuestPc, engine as tlb},
    arena::table::Geometry,
    isa::{
        self, Action, Atomic, Branch, CacheOp, Decoded, Writeback,
        encode::{EncodeError, Encoder, Label},
        rename::{self, RenameError},
    },
};
use std::collections::{BTreeMap, BTreeSet};

mod aliases;
mod branch;
mod emit;
mod region;
#[cfg(test)]
mod tests;

use aliases::Aliases;
use region::{ends_block, is_self_loop, source_region};
pub use region::{required_source_words, source_words};

const ANCHOR: Reg = match Reg::new(28) {
    Some(r) => r,
    None => panic!(),
};
const ENGINE_REGS: [Reg; 3] = [Reg::X16, Reg::X17, ANCHOR];

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("代码块输入不完整")]
    Input,
    #[error("寄存器重命名: {0}")]
    Rename(#[from] RenameError),
    #[error("代码发射: {0}")]
    Encode(#[from] EncodeError),
    #[error("指令同时使用的寄存器超过当前分配形状")]
    Registers,
    #[error("编译元数据: {0}")]
    Metadata(&'static str),
}

/// 一个块只处理完整指令,遇到控制流/系统边界立即终止。输入由 runtime
/// 从实际映射读出,这里不读取客体内存,也不发射访存边界检查。
pub fn compile(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    compile_impl(pc, words, entry, geometry, false)
}
pub fn compile_checked(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    compile_impl(pc, words, entry, geometry, true)
}
fn compile_impl(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
    check_source: bool,
) -> Result<Emission, CompileError> {
    if words.is_empty() || pc.0 & 3 != 0 {
        return Err(CompileError::Input);
    }
    let mut instructions = Vec::new();
    let mut touches = RegSet::default();
    let mut vector_dirty = false;
    let region = source_region(pc, words);
    let length = region.length;
    let track_targets = !region.exclusive
        && matches!(
            isa::decode(words[length - 1], pc.0 + (length - 1) as u64 * 4).action,
            Action::Branch(Branch::Indirect {
                link: false,
                returning: false,
                ..
            })
        );
    let mut facts = [None; 31];
    for (index, word) in words[..length].iter().enumerate() {
        if !region.reachable.contains(&index) {
            continue;
        }
        let mut instruction = isa::decode(*word, pc.0 + index as u64 * 4);
        let known_target = if region.exclusive {
            region.resolved.get(&index).copied()
        } else if track_targets
            && let Action::Branch(Branch::Indirect {
                reg,
                link: false,
                returning: false,
            }) = instruction.action
        {
            facts
                .get(reg.index() as usize)
                .copied()
                .flatten()
                .filter(|known: &super::constants::Known| known.relative && known.value & 3 == 0)
                .map(|known| known.value)
        } else {
            None
        };
        if let Some(target) = known_target {
            instruction.action = Action::Branch(Branch::Direct {
                target,
                link: false,
            });
        }
        if track_targets {
            facts = super::constants::transfer(facts, &instruction);
        }
        touches = touches.union(instruction.touches);
        vector_dirty |= instruction.vector;
        instructions.push(instruction);
    }
    let aliases = Aliases::allocate(touches, &instructions)?;
    let fused = region.exclusive
        || instructions.iter().any(|instruction| {
            matches!(instruction.action, Action::Branch(_))
                && instruction.pc + 4 < pc.0 + length as u64 * 4
        });
    let mut compiler = Compiler {
        code: Encoder::new(),
        literals: Vec::new(),
        relocations: Vec::new(),
        recipes: Vec::new(),
        exits: Vec::new(),
        entry,
        pin: entry.pin.map(|pin| pin.logical_base),
        aliases,
        pc,
        geometry,
        region_end: pc.0 + length as u64 * 4,
        internal: BTreeMap::new(),
        back_targets: BTreeSet::new(),
        cold: Vec::new(),
    };
    if fused {
        for instruction in &instructions {
            let label = compiler.code.label();
            compiler.internal.insert(instruction.pc, label);
        }
        for instruction in &instructions {
            let target = match instruction.action {
                Action::Branch(
                    Branch::Direct {
                        target,
                        link: false,
                    }
                    | Branch::Condition { target, .. }
                    | Branch::Compare { target, .. }
                    | Branch::Test { target, .. },
                ) => target,
                _ => continue,
            };
            if target <= instruction.pc && compiler.internal.contains_key(&target) {
                compiler.back_targets.insert(target);
            }
        }
    }
    compiler.code.bti();
    let source_check_resume = if check_source {
        compiler.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
        compiler.requested(pc, entry.id);
        compiler.runtime(RuntimeSymbol::SourceCheck);
        let offset = compiler.code.offset() as u32;
        compiler.code.bti();
        Some(offset)
    } else {
        None
    };
    compiler.poll(pc);
    let body_offset = compiler.code.offset() as u32;
    compiler.aliases.enter(&mut compiler.code);
    let unrolled = !check_source && is_self_loop(pc, &instructions);
    if unrolled {
        compiler.self_loop(&instructions)?;
    } else {
        for instruction in &instructions {
            if let Some(label) = compiler.internal.get(&instruction.pc).copied() {
                let checked_backedge = (check_source
                    && compiler.back_targets.contains(&instruction.pc))
                .then(|| compiler.code.label());
                if let Some(body) = checked_backedge {
                    // 顺序进入已核对的块无需再退出；只有内部跳回走检查。
                    compiler.code.branch(body);
                }
                compiler.code.bind(label);
                if compiler.back_targets.contains(&instruction.pc) {
                    if check_source {
                        compiler.aliases.leave(&mut compiler.code);
                        compiler.requested(GuestPc(instruction.pc), ContractId(0));
                        compiler.runtime(RuntimeSymbol::SourceCheck);
                    } else {
                        compiler.region_poll(GuestPc(instruction.pc));
                    }
                }
                if let Some(body) = checked_backedge {
                    compiler.code.bind(body);
                }
                // 每个内部目标都可能有多个前驱,不借用线性扫描的钉状态。
                compiler.pin = None;
            }
            compiler
                .aliases
                .begin_instruction(&mut compiler.code, instruction)?;
            if matches!(
                instruction.action,
                Action::Branch(
                    Branch::Direct { link: false, .. }
                        | Branch::Condition { .. }
                        | Branch::Compare { .. }
                        | Branch::Test { .. }
                )
            ) && (region.exclusive || instruction.pc + 4 < compiler.region_end)
            {
                let mut branch = instruction.clone();
                if compiler.aliases.vectors.is_some() {
                    if let Action::Branch(Branch::Compare { reg, .. } | Branch::Test { reg, .. }) =
                        &mut branch.action
                    {
                        compiler.code.mov(Reg::X17, compiler.aliases.reg(*reg));
                        *reg = Reg::X17;
                    }
                    compiler.aliases.finish_instruction(&mut compiler.code);
                }
                compiler.region_branch(&branch)?;
            } else {
                compiler.instruction(instruction)?;
                if !ends_block(&instruction.action) {
                    compiler.aliases.finish_instruction(&mut compiler.code);
                }
                if region.exclusive
                    && matches!(instruction.action,Action::Memory(memory) if memory.atomic==Atomic::StoreExclusive)
                {
                    // 区域可能还有另一分支的终结点。成功/失败都从真正
                    // 的 STXR 下一条重新定位,不落入不相邻的发射标签。
                    compiler.direct(GuestPc(instruction.pc + 4));
                } else if region.exclusive
                    && !ends_block(&instruction.action)
                    && !region
                        .reachable
                        .contains(&(((instruction.pc + 4 - pc.0) / 4) as usize))
                {
                    compiler.direct(GuestPc(instruction.pc + 4));
                }
            }
        }
    }
    if !region.exclusive
        && !instructions.last().is_some_and(|i| {
            matches!(
                i.action,
                Action::Branch(_)
                    | Action::Syscall
                    | Action::InstructionSync
                    | Action::Reject(_)
                    | Action::Cache {
                        operation: CacheOp::Invalidate,
                        ..
                    }
            )
        })
    {
        compiler.direct(GuestPc(pc.0 + length as u64 * 4));
    }
    compiler.cold_paths();
    compiler.pool();
    let source: Vec<u8> = words[..length]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let emission = Emission {
        guest_pc: pc,
        source_bytes: source.len() as u32,
        instruction_budget: length as u32 * if unrolled { 2 } else { 1 },
        source_hash: xxhash_rust::xxh3::xxh3_64(&source),
        source_words: words[..length].to_vec(),
        code: compiler.code.finish()?,
        body_offset,
        source_check_resume,
        relocations: compiler.relocations,
        fault_recipes: compiler.recipes,
        exits: compiler.exits,
        entry,
        touches,
        vector_dirty,
    };
    emission.validate().map_err(CompileError::Metadata)?;
    Ok(emission)
}

struct Compiler {
    code: Encoder,
    literals: Vec<(Label, RelocationKind)>,
    relocations: Vec<Relocation>,
    recipes: Vec<FaultRecipe>,
    exits: Vec<Exit>,
    entry: EntryContract,
    pin: Option<Base>,
    aliases: Aliases,
    pc: GuestPc,
    geometry: Geometry,
    region_end: u64,
    internal: BTreeMap<u64, Label>,
    back_targets: BTreeSet<u64>,
    cold: Vec<Cold>,
}

/// 推迟到块尾发射的冷路径。
enum Cold {
    /// 块入口轮询命中:按入口契约交给安全点。
    Safepoint {
        label: Label,
        pc: GuestPc,
        contract: ContractId,
    },
    /// 区域内轮询命中:先按当时的别名状态归还寄存器。
    RegionSafepoint {
        label: Label,
        pc: GuestPc,
        aliases: Aliases,
    },
}
