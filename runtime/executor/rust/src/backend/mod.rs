//! 共享 A64 后端：编译驱动和恢复布局登记，具体发射按职责分模块。
#![forbid(unsafe_code)]
#![expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate identity Into conversions"
)]
#![expect(
    clippy::too_many_arguments,
    reason = "code-generation emitters pass explicit decoded operands without artificial wrapper structs"
)]
#![expect(
    clippy::identity_op,
    reason = "dynasm immediate and bit-width operands expand fixed zero/identity ops"
)]

mod a64;
mod aliases;
mod arithmetic;
mod artifact;
mod cache;
mod compile;
mod control;
mod emit;
mod liveness;
mod memory;
mod registers;
mod shadow;
mod vector;

pub use crate::soft_mmu::{SoftMmuMode, SoftMmuPlan};
pub use artifact::{
    Artifact, ExitSlot, ExitSlotKind, GuestPcRelocation, RecoveryTable, StatePoint,
};
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
pub(crate) use artifact::{CachedPackage, MaterializedPackage};
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
pub(crate) use compile::{X64_FAST_FORWARD_LEN, x64_fast_forward_target};
#[cfg_attr(
    all(
        not(test),
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        ))
    ),
    expect(
        unused_imports,
        reason = "consumed by A64 hosted runtime batch SP deopt"
    )
)]
pub(crate) use memory::collect_block_sp_access_pcs;

use crate::{
    frontend::{self, DecodeError},
    ir::*,
    recovery::{Layout, Pc},
    source::{Isa, Source},
    target::Target,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("非法的 x64 栈操作: isa={isa:?}, pc={pc:#x}, width={width:?}")]
    X64Stack { isa: Isa, pc: u64, width: Width },
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("不合法的共享操作寄存器")]
    Register,
    #[error("当前后端尚未实现此操作: {0}")]
    Unsupported(&'static str),
    #[error("发射重定位失败: {0}")]
    Relocation(String),
}

/// 直线前驱留下的标志知识，只对紧随的消费者有效；任何改写标志的指令都会替换它。
#[derive(Clone, Copy)]
pub(in crate::backend) enum KnownFlags {
    /// 整数 ALU 运算：NZCV 与 x86 标志一一对应。
    Arithmetic(Binary),
    /// FP 比较已提交 RFLAGS，且 NZCV 仍是 FCMP 的结果。
    FpCompare,
}

/// 一个恢复区间的完整状态。搬到产物末尾的冷代码原样沿用热路径的区间，不按末尾的
/// 向量状态重算 clear_vectors。
#[derive(Clone, Copy, PartialEq)]
pub(in crate::backend) struct ActivePoint {
    pc: Pc,
    layout: u32,
    memory: bool,
    clear_vectors: u32,
}

/// 区域内分支目标的标签；每条指令都要查询，键只来自本次编译。
type Labels = HashMap<u64, DynamicLabel, foldhash::fast::FixedState>;

pub struct Compiler {
    code: VecAssembler<Aarch64Relocation>,
    labels: Labels,
    local_returns: control::ReturnLabels,
    atomic_resumes: BTreeMap<u64, control::AtomicResume>,
    points: Vec<StatePoint>,
    isa: Isa,
    x64_address_width: Option<crate::target::X64AddressWidth>,
    x64_fast_nan: bool,
    x64_fast_round: crate::target::X64FastRound,
    x64_tso: crate::target::X64TsoMode,
    x64_avx_enabled: bool,
    x64_avx2_enabled: bool,
    native_lse: bool,
    native_aes: bool,
    native_pmull: bool,
    native_crc: bool,
    native_lrcpc: bool,
    native_lrcpc2: bool,
    native_lrcpc3: bool,
    /// 已命中非对齐 `BUS_ADRALN` 而降级为 Half-Barrier 的 x64 guest PC 集合。
    tso_unaligned: BTreeSet<u64>,
    /// 当前正在发射的 guest 指令 PC，供不显式传 PC 的 `emit_load`/`emit_store` 共享 TSO 判定。
    current_pc: u64,
    mmx_pc: Option<u64>,
    stop: DynamicLabel,
    native: Option<control::NativeLabels>,
    known_flags: Option<KnownFlags>,
    /// 当前直线前驱是普通 ROL/ROR；其记录直接保存后续旋转仍需的 PF/AF/ZF/SF。
    known_plain_rotate: bool,
    /// 当前直线前驱是 SHL/SHR/SAR；普通旋转可直接使用其结果派生保留位。
    known_shift: Option<Width>,
    /// 当前直线前驱是 INC/DEC；其记录在 x22 bit 6 保存沿用的 CF。
    known_preserved_carry: bool,
    /// x64 的 x19–x22 记录可能已不同于 Frame.deferred；产物入口与合流处为真。
    x64_deferred_dirty: bool,
    /// 当前指令的标志写入在被读取前就会被覆盖：直接写目的，不维护延迟记录。
    x64_flags_dead: bool,
    deferred_conditions: Vec<control::DeferredCondition>,
    minmax_nans: Vec<vector::MinmaxNan>,
    /// 每个检查点都要查询；键只来自本次编译，固定种子的快速散列足够。
    layouts: HashMap<Layout, u32, foldhash::fast::FixedState>,
    active_pc: Pc,
    active_layout: u32,
    active_memory: bool,
    active_clear_vectors: u32,
    active_start: u32,
    sp_faults: Vec<(DynamicLabel, u64, u8)>,
    x64_faults: Vec<(DynamicLabel, u64, u8, ExitKind, u32)>,
    x87_fault_dispatches: Vec<(DynamicLabel, u64, u8, u32)>,
    x87_fallbacks: Vec<control::X87Fallback>,
    x87_slow_runs: Vec<control::X87SlowRun>,
    /// 出口的查表与未命中路径，放到产物末尾：入口标签、出口内的恢复点、目标、
    /// 待提交的转移、出口类型与长度。
    cold_exits: Vec<control::ColdExit>,
    far_exits: Vec<control::FarExit>,
    native_trampolines: Vec<compile::NativeTrampoline>,
    branch_sites: Vec<control::BranchSite>,
    branch_layout: control::BranchLayout,
    aliases: aliases::Aliases,
    vector_state: vector::upper::VectorState,
    recovery_base: Layout,
    recovery_base_id: u32,
    rebase_safe: bool,
    guest_pc_relocations: Vec<GuestPcRelocation>,
    /// 常数出口的槽与离场桩；目标、出口类型与长度相同的出口共用一个槽。
    exit_slots: Vec<control::SlotLabels>,
    /// LDR（literal）读取的 64 位常数，放在出口槽之后。
    literals: Vec<(DynamicLabel, u64)>,
    /// 来源附带的编译期 guest 数据，见 [`crate::source::Reads`]。
    reads: crate::source::Reads,
    shadows: shadow::Shadows,
    /// `Isa::X86` 受守卫有位移影子的无影子慢路径标签（PC -> 慢路径指令起点）。
    x86_slow_labels: Labels,
    /// 启用块内 x87 `d20..d27` 缓存；无影子慢路径体关闭以避免冷路径膨胀。
    x87_cache_enabled: bool,
    /// 本条指令进入前 x16 缓存的 A64 映射基址（`x16 == B + Xn`，仅限普通非保留非别名 GPR）。
    a64_reuse_base: Option<u8>,
    /// 本条指令结束后仍保留在 x16 的 A64 映射基址，供下一条顺序指令消费。
    a64_mapped_base: Option<u8>,
    /// Soft-MMU 编译模式、A64 独占区计划与冷桩队列。
    soft_mmu: memory::SoftMmuState,
}

impl Compiler {
    /// 由源码、依赖、目标及编译条件共同决定；不含进程地址或运行帧。
    pub const FINGERPRINT: &str = env!("SHIM_COMPILER_FINGERPRINT");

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
                clear_vectors: self.active_clear_vectors,
            });
        }
        self.active_start = end;
    }

    fn checkpoint(&mut self, pc: Pc, layout: u32, memory: bool) {
        let point = self.make_point(pc, layout, memory);
        self.restore_point(point);
    }

    /// 出口在 leave_aliases 之后：现场已是规范 bank，不叠加区域别名的基础布局。
    fn checkpoint_exit(&mut self, pc: Pc) {
        let pc = match self.mmx_pc {
            Some(pc) => Pc::Guest(pc),
            None => pc,
        };
        let pc = self.vector_state.checkpoint_pc(pc);
        self.checkpoint_raw(pc, 0, false);
    }

    fn checkpoint_raw(&mut self, pc: Pc, layout: u32, memory: bool) {
        let pc = if self.isa == Isa::X86 {
            match pc {
                Pc::Guest(addr) => Pc::Guest(u64::from(addr as u32)),
                Pc::TargetConstant(addr) => Pc::TargetConstant(u64::from(addr as u32)),
                other => other,
            }
        } else {
            pc
        };
        let clear_vectors = self.vector_state.clear_vectors(pc);
        self.restore_point(ActivePoint {
            pc,
            layout,
            memory,
            clear_vectors,
        });
    }

    fn active_point(&self) -> ActivePoint {
        ActivePoint {
            pc: self.active_pc,
            layout: self.active_layout,
            memory: self.active_memory,
            clear_vectors: self.active_clear_vectors,
        }
    }

    fn restore_point(&mut self, point: ActivePoint) {
        if self.active_point() == point {
            return;
        }
        self.flush();
        self.active_pc = point.pc;
        self.active_layout = point.layout;
        self.active_memory = point.memory;
        self.active_clear_vectors = point.clear_vectors;
    }

    fn layout(&mut self, mut layout: Layout) -> u32 {
        if !self.vector_state.publish_completion() {
            layout.complete_vector = None;
        }
        if self.recovery_base_id != 0 {
            for binding in &self.recovery_base.bindings {
                if !layout
                    .bindings
                    .iter()
                    .any(|value| value.register == binding.register)
                {
                    layout.bindings.push(*binding);
                }
            }
            for &(slot, location) in &self.recovery_base.tls {
                if !layout.tls.iter().any(|(current, _)| *current == slot) {
                    layout.tls.push((slot, location));
                }
            }
            layout.saved_vectors |= self.recovery_base.saved_vectors;
            if layout.fpcr.is_none() {
                layout.fpcr = self.recovery_base.fpcr;
            }
            if layout.fpsr.is_none() {
                layout.fpsr = self.recovery_base.fpsr;
            }
            if layout.complete_binary.is_none() {
                layout.complete_binary = self.recovery_base.complete_binary.clone();
            }
            if layout.x64_flags.is_none() {
                layout.x64_flags = self.recovery_base.x64_flags.clone();
            }
            if layout.x87_cache.is_none() {
                layout.x87_cache = self.recovery_base.x87_cache;
            }
        }
        self.raw_layout(layout)
    }

    fn raw_layout(&mut self, layout: Layout) -> u32 {
        let next = self.layouts.len() as u32;
        *self.layouts.entry(layout).or_insert(next)
    }

    pub(super) fn raw_layout_ref(&mut self, layout: &Layout) -> u32 {
        if let Some(&id) = self.layouts.get(layout) {
            return id;
        }
        let next = self.layouts.len() as u32;
        self.layouts.insert(layout.clone(), next);
        next
    }

    pub(super) fn sync_recovery_base(&mut self) {
        self.recovery_base_id = if let Some(&id) = self.layouts.get(&self.recovery_base) {
            id
        } else {
            let next = self.layouts.len() as u32;
            self.layouts.insert(self.recovery_base.clone(), next);
            next
        };
    }

    /// 本条 A64 指令未触碰 x16 时，只要没有改写缓存基址寄存器本身，就沿用 x16 == B + Xn。
    pub(super) fn preserve_a64_mapped_base(&mut self, written_hardware: Option<u8>) {
        if self.isa == Isa::A64
            && let Some(base) = self.a64_reuse_base
            && written_hardware != Some(base)
        {
            self.a64_mapped_base = Some(base);
        }
    }
}

#[cfg(test)]
mod tests;
