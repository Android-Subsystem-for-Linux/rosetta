//! Soft-MMU 慢路径代码发射：零额外 GPR、零 NZCV 改写内联转换，冷桩与跨 4 KiB 跳板汇总。

mod exclusive;
mod fast_path;
mod slot;
mod sp_cache;
mod split_analysis;
mod x64;

pub(in crate::backend) use fast_path::SoftMmuFastPath;
pub(crate) use sp_cache::collect_block_sp_access_pcs;

use super::{CompileError, Compiler};
use crate::{
    backend::{ActivePoint, aliases::Place, control::range::ConditionalBranch},
    ir::*,
    recovery::Pc,
    soft_mmu::{
        PTE_EFF_R_BIT, PTE_EFF_W_BIT, SOFT_MMU_BRK_CACHE_READ, SOFT_MMU_BRK_CACHE_WRITE,
        SOFT_MMU_BRK_OOB_READ, SOFT_MMU_BRK_OOB_WRITE, SOFT_MMU_BRK_SLOW_READ,
        SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuMode, SoftMmuPlan,
    },
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

/// 编译期拥有的 Soft-MMU 模式（避免在公开 `Compiler` 上引入生命周期参数）。
#[derive(Clone, Debug, Default)]
pub(in crate::backend) enum OwnedSoftMmuMode {
    #[default]
    Direct,
    SingleStep,
    Deopt(SoftMmuPlan),
}

impl OwnedSoftMmuMode {
    pub(in crate::backend) fn from_mode(mode: SoftMmuMode<'_>) -> Self {
        match mode {
            SoftMmuMode::Direct => Self::Direct,
            SoftMmuMode::SingleStep => Self::SingleStep,
            SoftMmuMode::Deopt(plan) => Self::Deopt(plan.clone()),
        }
    }

    pub(in crate::backend) const fn is_single_step(&self) -> bool {
        matches!(self, Self::SingleStep)
    }

    pub(in crate::backend) fn deopts_pc(&self, pc: u64) -> bool {
        match self {
            Self::Direct => false,
            Self::SingleStep => true,
            Self::Deopt(plan) => plan.deopt_pcs.contains(&pc),
        }
    }
}

/// 单次访存的 Soft-MMU 权限与冷桩类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum SoftMmuAccess {
    Read,
    Write,
    CacheRead,
    CacheWrite,
}

impl SoftMmuAccess {
    pub(in crate::backend) const fn perm_bit(self) -> u8 {
        match self {
            Self::Read | Self::CacheRead => PTE_EFF_R_BIT as u8,
            Self::Write | Self::CacheWrite => PTE_EFF_W_BIT as u8,
        }
    }

    pub(in crate::backend) const fn slow_brk(self) -> u16 {
        match self {
            Self::Read => SOFT_MMU_BRK_SLOW_READ,
            Self::Write => SOFT_MMU_BRK_SLOW_WRITE,
            Self::CacheRead => SOFT_MMU_BRK_CACHE_READ,
            Self::CacheWrite => SOFT_MMU_BRK_CACHE_WRITE,
        }
    }

    pub(in crate::backend) const fn oob_brk(self) -> u16 {
        match self {
            Self::Read | Self::CacheRead => SOFT_MMU_BRK_OOB_READ,
            Self::Write | Self::CacheWrite => SOFT_MMU_BRK_OOB_WRITE,
        }
    }
}

/// A64 独占区整区 Soft-MMU 执行策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(in crate::backend) enum A64ExclusiveSoftMmu {
    /// 非去优化（`Direct` 或去优化集合未命中本独占区）。
    #[default]
    None,
    /// `LDXR`/`LDXP` 前预解 `excl_host_va`（bit 63 = `!EFF_W`），`LDXR..STXR` 内零访存。
    PreResolved { base: Register, carrier: Place },
    /// 混合访存或基址变化：块入口 `AtomicBegin` 串行化，独占指令退化为普通 Soft-MMU 访存。
    AtomicSync,
}

/// `.Lslow_cross` 桩进入跳板前的冷路径准备动作（均在 `SOFT_MMU_EA` 已保存后用 `x17` 执行）。
#[derive(Clone, Copy, Debug)]
pub(in crate::backend) enum CrossPrepare {
    None,
    Immediate(u64),
    GuestPc(u64),
    Register(Register),
}

/// 挂起在产物末尾发射的跨 4 KiB 跳板冷桩。
pub(in crate::backend) struct SoftMmuCrossStub {
    pub(in crate::backend) label: DynamicLabel,
    pub(in crate::backend) fault_point: ActivePoint,
    pub(in crate::backend) resume_point: ActivePoint,
    pub(in crate::backend) resume_label: DynamicLabel,
    pub(in crate::backend) desc: SoftMmuCrossDesc,
    pub(in crate::backend) slow_brk: u16,
    pub(in crate::backend) prepare: CrossPrepare,
    pub(in crate::backend) reload_x16: bool,
}

/// 挂起在 `Compiler` 上的 Soft-MMU 编译状态与冷桩队列。
#[derive(Default)]
pub(in crate::backend) struct SoftMmuState {
    pub(in crate::backend) mode: OwnedSoftMmuMode,
    pub(in crate::backend) a64_exclusive: A64ExclusiveSoftMmu,
    bypass_soft_mmu: bool,
    sp_cache_carrier: Option<u8>,
    sp_cached_pcs: std::collections::BTreeSet<u64>,
    slow_stubs: Vec<(DynamicLabel, ActivePoint, u16)>,
    cross_stubs: Vec<SoftMmuCrossStub>,
    excl_write_stubs: Vec<(DynamicLabel, ActivePoint, Register)>,
}

impl SoftMmuState {
    pub(in crate::backend) fn new(
        mode: OwnedSoftMmuMode,
        a64_exclusive: A64ExclusiveSoftMmu,
    ) -> Self {
        Self {
            mode,
            a64_exclusive,
            bypass_soft_mmu: false,
            sp_cache_carrier: None,
            sp_cached_pcs: std::collections::BTreeSet::new(),
            slow_stubs: Vec::new(),
            cross_stubs: Vec::new(),
            excl_write_stubs: Vec::new(),
        }
    }

    pub(in crate::backend) fn enter_fast_body(&mut self, fast_path: &SoftMmuFastPath) {
        match fast_path {
            SoftMmuFastPath::None => {}
            SoftMmuFastPath::FastSlowSplit { .. } => {
                self.bypass_soft_mmu = true;
                self.sp_cache_carrier = None;
                self.sp_cached_pcs.clear();
            }
            SoftMmuFastPath::A64SpCache {
                carrier,
                cached_pcs,
                ..
            } => {
                self.bypass_soft_mmu = false;
                self.sp_cache_carrier = Some(*carrier);
                self.sp_cached_pcs = cached_pcs.clone();
            }
        }
    }

    pub(in crate::backend) fn enter_slow_body(&mut self) {
        self.bypass_soft_mmu = false;
        self.sp_cache_carrier = None;
        self.sp_cached_pcs.clear();
    }
}

impl Compiler {
    pub(in crate::backend) fn is_soft_mmu(&self, pc: u64) -> bool {
        if self.soft_mmu.bypass_soft_mmu {
            return false;
        }
        if self.soft_mmu.sp_cache_carrier.is_some() && self.soft_mmu.sp_cached_pcs.contains(&pc) {
            return false;
        }
        self.soft_mmu.mode.deopts_pc(pc)
    }

    pub(super) fn sp_cache_carrier(&self, pc: u64, base: Value) -> Option<u8> {
        if base == Value::Register(Register::Sp)
            && let Some(carrier) = self.soft_mmu.sp_cache_carrier
            && self.soft_mmu.sp_cached_pcs.contains(&pc)
        {
            return Some(carrier);
        }
        None
    }

    pub(in crate::backend) fn a64_exclusive_soft_mmu(&self) -> A64ExclusiveSoftMmu {
        self.soft_mmu.a64_exclusive
    }

    /// 构造与 [`Compiler::checkpoint`] 语义一致的 `ActivePoint`，不改动当前激活点。
    pub(in crate::backend) fn make_point(&self, pc: Pc, layout: u32, memory: bool) -> ActivePoint {
        let (pc, layout) = if let Some(pc) = self.mmx_pc {
            (Pc::Guest(pc), 0)
        } else {
            (pc, layout)
        };
        let layout = if layout == 0 && pc != Pc::Exit {
            self.recovery_base_id
        } else {
            layout
        };
        let pc = self.vector_state.checkpoint_pc(pc);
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
        ActivePoint {
            pc,
            layout,
            memory,
            clear_vectors,
        }
    }

    /// 登记一个 `.Lslow` / `.Lslow_oob` `BRK #imm` 冷桩，同 `(ActivePoint, brk_imm)` 去重。
    pub(in crate::backend) fn queue_soft_mmu_slow(
        &mut self,
        fault_point: ActivePoint,
        brk_imm: u16,
    ) -> DynamicLabel {
        if let Some((label, ..)) = self
            .soft_mmu
            .slow_stubs
            .iter()
            .find(|(_, point, imm)| *point == fault_point && *imm == brk_imm)
        {
            return *label;
        }
        let label = self.code.new_dynamic_label();
        self.soft_mmu.slow_stubs.push((label, fault_point, brk_imm));
        label
    }

    /// 登记一个 `.Lslow_cross` 跨 4 KiB 跳板冷桩。
    pub(in crate::backend) fn queue_soft_mmu_cross(&mut self, stub: SoftMmuCrossStub) {
        self.soft_mmu.cross_stubs.push(stub);
    }

    /// 登记 A64 `PreResolved` `STXR`/`STXP` 在 `!EFF_W` 时重读 `base -> x16` 并触发 `BRK #0x7001` 的冷桩。
    pub(in crate::backend) fn queue_soft_mmu_excl_write(
        &mut self,
        fault_point: ActivePoint,
        base: Register,
    ) -> DynamicLabel {
        let label = self.code.new_dynamic_label();
        self.soft_mmu
            .excl_write_stubs
            .push((label, fault_point, base));
        label
    }

    /// 内联 Soft-MMU 地址转换（零额外 GPR，零 NZCV 改写）：
    /// - 输入：`x16 = guest_ea`（x86 已零扩展为 64 位）；
    /// - 输出：`x16 = host_va`（`track_write_perm` 为真且 `PTE != 0 && EFF_W == 0` 时置 bit 63）；
    /// - 仅改写 `x16`/`x17`，保留全部其他寄存器与 NZCV；
    /// - `SingleStep` 模式下在 `=>uniform:` 无条件写 `Frame::SOFT_MMU_EA` 以供 `SIGBUS` 恢复 `si_addr`。
    pub(in crate::backend) fn emit_soft_mmu_translate(
        &mut self,
        bytes: u8,
        access: SoftMmuAccess,
        cross_label: Option<DynamicLabel>,
        fault_point: ActivePoint,
        track_write_perm: bool,
    ) {
        debug_assert!(bytes >= 1);
        debug_assert!(fault_point.memory);
        let translate_point = ActivePoint {
            memory: false,
            ..fault_point
        };
        self.restore_point(translate_point);

        if bytes > 1
            && let Some(cross) = cross_label
        {
            dynasm!(self.code; .arch aarch64;
                add x17, x16, u32::from(bytes - 1);
                eor x17, x17, x16
            );
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: 12,
                    nonzero: true,
                },
                cross,
            );
        }

        let oob_stub = self.queue_soft_mmu_slow(fault_point, access.oob_brk());
        let slow_stub = self.queue_soft_mmu_slow(fault_point, access.slow_brk());
        let uniform = self.code.new_dynamic_label();

        // 无符号越界判定：当且仅当 0 <= x16 < window_size (<= 2^44 < 2^63) 时 bit 63 为 1。
        self.load64(17, Frame::WINDOW_SIZE);
        dynasm!(self.code; .arch aarch64;
            sub x17, x16, x17;
            bic x17, x17, x16
        );
        self.conditional_branch(
            ConditionalBranch::Bit {
                register: 17,
                bit: 63,
                nonzero: false,
            },
            oob_stub,
        );

        // 平坦 4 KiB PTE 查询：ROR X16,#12 / LDR X17,[X17,W16,UXTW #3] / ROR X16,#52。
        self.load64(17, Frame::PAGE_TABLE);
        self.code.push_u32(0x93d0_3210); // ROR X16, X16, #12
        self.code.push_u32(0xf870_5a31); // LDR X17, [X17, W16, UXTW #3]
        self.code.push_u32(0x93d0_d210); // ROR X16, X16, #52

        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 17,
                wide: true,
                nonzero: false,
            },
            uniform,
        );
        self.conditional_branch(
            ConditionalBranch::Bit {
                register: 17,
                bit: access.perm_bit(),
                nonzero: false,
            },
            slow_stub,
        );

        if track_write_perm {
            let has_write = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: PTE_EFF_W_BIT as u8,
                    nonzero: true,
                },
                has_write,
            );
            if self.soft_mmu.mode.is_single_step() {
                self.store64(16, Frame::SOFT_MMU_EA);
            }
            dynasm!(self.code; .arch aarch64;
                and x17, x17, 0xffff_ffff_ffff_f000;
                add x16, x27, x16;
                add x16, x16, x17;
                orr x16, x16, 0x8000_0000_0000_0000;
                b =>done;
                =>has_write;
                and x17, x17, 0xffff_ffff_ffff_f000;
                =>uniform
            );
            if self.soft_mmu.mode.is_single_step() {
                self.store64(16, Frame::SOFT_MMU_EA);
            }
            dynasm!(self.code; .arch aarch64;
                add x16, x27, x16;
                add x16, x16, x17;
                =>done
            );
        } else {
            dynasm!(self.code; .arch aarch64;
                and x17, x17, 0xffff_ffff_ffff_f000;
                =>uniform
            );
            if self.soft_mmu.mode.is_single_step() {
                self.store64(16, Frame::SOFT_MMU_EA);
            }
            dynasm!(self.code; .arch aarch64;
                add x16, x27, x16;
                add x16, x16, x17
            );
        }
    }

    /// 产物末尾集中发射全部 Soft-MMU 冷桩（`.Lslow`/`.Lslow_oob`、独占写退场桩与 `.Lslow_cross`）。
    pub(in crate::backend) fn finish_soft_mmu_stubs(&mut self) -> Result<(), CompileError> {
        for (label, point, brk_imm) in std::mem::take(&mut self.soft_mmu.slow_stubs) {
            self.restore_point(point);
            self.code.dynamic_label(label);
            self.code.push_u32(0xd420_0000 | (u32::from(brk_imm) << 5));
        }
        for (label, point, base) in std::mem::take(&mut self.soft_mmu.excl_write_stubs) {
            self.restore_point(point);
            self.code.dynamic_label(label);
            let hw = self.read(Value::Register(base), 16)?;
            if hw != 16 {
                dynasm!(self.code; .arch aarch64; mov x16, X(hw));
            }
            self.code
                .push_u32(0xd420_0000 | (u32::from(SOFT_MMU_BRK_SLOW_WRITE) << 5));
        }
        for stub in std::mem::take(&mut self.soft_mmu.cross_stubs) {
            self.restore_point(stub.fault_point);
            self.code.dynamic_label(stub.label);
            self.store64(16, Frame::SOFT_MMU_EA);
            match stub.prepare {
                CrossPrepare::None => {}
                CrossPrepare::Immediate(value) => {
                    self.constant(17, value);
                    self.store64(17, Frame::SOFT_MMU_VAL);
                }
                CrossPrepare::GuestPc(value) => {
                    self.guest_constant(17, value);
                    self.store64(17, Frame::SOFT_MMU_VAL);
                }
                CrossPrepare::Register(register) => {
                    let hw = self.read(Value::Register(register), 17)?;
                    self.store64(hw, Frame::SOFT_MMU_VAL);
                }
            }
            // ADR+LDR+BR 占 12 字节：若当前偏移按 8 对齐则补 4 字节 NOP，确保内嵌 `.u64 DESC`
            // 与 `=>ret_label` 均 8 字节对齐。
            if self.offset().is_multiple_of(8) {
                self.code.push_u32(0xd503_201f); // NOP
            }
            let ret_label = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64;
                adr x16, =>ret_label;
                ldr x17, [x28, Frame::SOFT_MMU_TRAMPOLINE];
                br x17;
                .u64 stub.desc.0;
                =>ret_label
            );
            // offset +0：helper 返回 fault/slow（x16 = 故障 guest_ea），仍在 fault_point。
            self.code
                .push_u32(0xd420_0000 | (u32::from(stub.slow_brk) << 5));
            // offset +4：helper 已提交并成功返回（及 `shim_soft_mmu_abort` `x16 = .Lret + 4` 恢复点）。
            self.restore_point(stub.resume_point);
            if stub.reload_x16 {
                self.load64(16, Frame::SOFT_MMU_VAL);
            }
            let resume_label = stub.resume_label;
            dynasm!(self.code; .arch aarch64; b =>resume_label);
        }
        Ok(())
    }
}
