//! 跨产物出口的内联查表；只保存相对标签，不持运行时指针。常数目标在出口原地
//! 发射单条 `B` 指令，由代码区随跳转表的准入与撤销原地改写（跨 ISA 互调保留产物
//! 末尾 8 字节数据槽）。
use super::range::ConditionalBranch;
use crate::{
    backend::{CompileError, Compiler, ExitSlot, artifact::ExitSlotKind},
    ir::ExitKind,
    recovery::Pc,
    state::{Frame, JumpLayout},
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};

#[cfg(test)]
mod tests;

/// 跳转表指向产物入口本身：查表命中与 Rust 入场看到同一规范现场。生成码中
/// 的每个 PC 都在某个产物内，控制通知总能按该产物的恢复点精确离场，入口
/// 不需要待处理检查。
pub(in crate::backend) struct NativeLabels {
    pub(in crate::backend) entry: DynamicLabel,
    /// 仅 `Isa::X64` 可衔接产物拥有共享 3 指令 `INTERWORK_NATIVE_CHECK` 出口桩，
    /// 不随 `native_code_bitmap` 运行时取值变化，保证 L2 持久缓存通用。
    pub(in crate::backend) native_check: Option<DynamicLabel>,
}

impl NativeLabels {
    pub(in crate::backend) fn new(
        code: &mut VecAssembler<Aarch64Relocation>,
        isa: crate::source::Isa,
    ) -> Self {
        Self {
            entry: code.new_dynamic_label(),
            native_check: (isa == crate::source::Isa::X64).then(|| code.new_dynamic_label()),
        }
    }
}

/// 出口目标此刻所在的位置。后两种只在回 Rust 时写入 Frame.pc。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum ExitTarget {
    Frame,
    /// 原生寄存器；出口代码不改写它。
    Register(u8),
    /// 编译期常数，随产物重定位。
    Constant(u64),
    /// 保留寄存器的 Frame 原位；出口前别名已写回，原位就是 guest 值。
    Home(u8),
}

impl ExitTarget {
    pub(in crate::backend) fn point(self) -> Pc {
        match self {
            Self::Frame => Pc::Target,
            Self::Register(register) => Pc::TargetRegister(register),
            Self::Constant(pc) => Pc::TargetConstant(pc),
            Self::Home(register) => Pc::TargetHome(register),
        }
    }
}

enum SlotKind {
    Branch {
        offset: u32,
        vacant: DynamicLabel,
        emit_stub: bool,
    },
    Data(DynamicLabel),
}

/// 一个常数出口槽：
/// - `Branch`：出口原地的 4 字节 `B` 指令，未准入时跳向产物末尾离场桩（同 `(isa, pc, kind, length)` 共用同一离场桩）；
/// - `Data`：产物末尾 8 字节数据槽（跨 ISA `ldr x24, =>slot` 读取），未准入时写 0，不发射离场桩。
pub(in crate::backend) struct SlotLabels {
    isa: crate::source::Isa,
    pc: u64,
    kind: ExitKind,
    length: u8,
    slot: SlotKind,
}

/// 出口留在产物末尾的部分：常数目标只有未命中离场；动态目标还有查表与写回。
pub(in crate::backend) struct ColdExit {
    label: DynamicLabel,
    point: crate::backend::ActivePoint,
    target: ExitTarget,
    pending: Option<PendingTransfer>,
    kind: ExitKind,
    length: u8,
}

/// x64 动态转移在出口内才提交的部分。查表期间按 `pc` 恢复为转移之前；命中时在
/// 跳转前、未命中时在规范地址检查后弹栈。目标不规范的 #GP 只可能在未命中时出现
/// （查表只接受 `2^GUEST_BITS` 以下的目标）。
#[derive(Clone, Copy)]
pub(in crate::backend) struct PendingTransfer {
    pub(in crate::backend) pc: u64,
    pub(in crate::backend) fault: DynamicLabel,
    /// RET 弹出的字节数；JMP 为 0。
    pub(in crate::backend) pop: u32,
}

impl Compiler {
    pub(super) fn chainable(kind: ExitKind) -> bool {
        matches!(
            kind,
            ExitKind::Jump | ExitKind::Call | ExitKind::Return | ExitKind::Fallthrough
        )
    }

    /// 可衔接出口（[`Self::chainable`]）：规范现场已恢复，目标在 target。命中直接跳到
    /// 目标入口；未命中时才写 Frame.pc 与出口类型回 Rust。全程不改写 NZCV 与向量
    /// 寄存器，只用 x16/x17。常数目标在出口原地发射单条 `B`：未准入时跳向产物末尾
    /// 离场桩，准入后由代码区原地改写为 `B target`；其余目标按本 ISA 的 Frame.tables
    /// 根两级查表，根为 0 时未命中。
    pub(super) fn native_exit(
        &mut self,
        kind: ExitKind,
        length: u8,
        target: ExitTarget,
        pending: Option<PendingTransfer>,
    ) {
        if self.native.is_none() {
            self.finish_transfer(target, pending);
            self.leave_with(kind, length);
            return;
        }
        match target {
            ExitTarget::Constant(pc) if pc >> JumpLayout::GUEST_BITS == 0 && pending.is_none() => {
                self.emit_branch_exit(pc, kind, length);
                return;
            }
            ExitTarget::Register(_) | ExitTarget::Frame | ExitTarget::Home(_) => {
                let miss = self.code.new_dynamic_label();
                self.cached_exit(miss, target, pending, kind, length);
                return;
            }
            ExitTarget::Constant(_) => {}
        }
        self.finish_transfer(target, pending);
        self.leave_with(kind, length);
    }

    /// condition 成立时转到产物末尾的 label，那里接着完成这个出口。
    fn cold_exit(
        &mut self,
        label: DynamicLabel,
        condition: ConditionalBranch,
        target: ExitTarget,
        pending: Option<PendingTransfer>,
        (kind, length): (ExitKind, u8),
    ) {
        self.cold_exits.push(ColdExit {
            label,
            point: self.active_point(),
            target,
            pending,
            kind,
            length,
        });
        self.conditional_branch(condition, label);
    }

    /// 动态目标先比对本线程查找缓存的一项：命中直接跳转；不中在产物末尾查表。
    fn cached_exit(
        &mut self,
        walk: DynamicLabel,
        target: ExitTarget,
        pending: Option<PendingTransfer>,
        kind: ExitKind,
        length: u8,
    ) {
        let pc = self.exit_pc(target);
        self.lookup_slot(pc);
        dynasm!(self.code; .arch aarch64; ldp x16, x17, [x17]);
        if let ExitTarget::Register(register) = target {
            dynasm!(self.code; .arch aarch64; eon x16, x16, X(register));
            self.cold_exit(
                walk,
                ConditionalBranch::Zero {
                    register: 16,
                    wide: true,
                    nonzero: true,
                },
                target,
                pending,
                (kind, length),
            );
        } else {
            let scratch = Frame::LOOKUP_SCRATCH + 8;
            dynasm!(self.code; .arch aarch64; str x17, [x28, scratch]);
            self.load64(17, Self::target_offset(target));
            dynasm!(self.code; .arch aarch64; eon x16, x16, x17);
            self.cold_exit(
                walk,
                ConditionalBranch::Zero {
                    register: 16,
                    wide: true,
                    nonzero: true,
                },
                target,
                pending,
                (kind, length),
            );
            self.load64(17, scratch);
        }
        if let Some(pending) = pending {
            self.commit_transfer(target, pending);
        }
        dynasm!(self.code; .arch aarch64; br x17);
    }

    /// 两级查表，查到后写回本线程查找缓存；x17 = 入口。
    fn table_exit(&mut self, target: ExitTarget, miss: DynamicLabel) {
        let pc = self.exit_pc(target);
        dynasm!(self.code; .arch aarch64;
            lsr x16, X(pc), JumpLayout::GUEST_BITS;
            cbnz x16, =>miss);
        self.table_root(miss);
        let pc = self.exit_pc(target);
        self.table_level(pc, JumpLayout::ROOT_SHIFT, JumpLayout::ROOT_BITS, miss);
        let pc = self.exit_pc(target);
        let (shift, bits) = (
            JumpLayout::leaf_shift(self.isa),
            JumpLayout::leaf_bits(self.isa),
        );
        let (leaf, entry) = (Frame::LOOKUP_SCRATCH, Frame::LOOKUP_SCRATCH + 8);
        dynasm!(self.code; .arch aarch64;
            ubfx x16, X(pc), shift, bits;
            add x17, x17, x16, lsl 3;
            ldr x16, [x17];
            cbz x16, =>miss;
            str x17, [x28, leaf];
            str x16, [x28, entry]);
        // 先写入空 PC 再写入口与新 PC：控制信号可能在任意指令边界打断写回并中止本次
        // 原生调用，直接先覆盖入口会留下（旧 !PC，新入口）的撕裂项。
        let pc = self.exit_pc(target);
        self.lookup_slot(pc);
        let other = 1u64 << shift;
        let pc = self.exit_pc(target);
        dynasm!(self.code; .arch aarch64;
            eor x16, X(pc), other;
            mvn x16, x16;
            str x16, [x17]);
        self.load64(16, entry);
        dynasm!(self.code; .arch aarch64; str x16, [x17, 8]);
        let pc = self.exit_pc(target);
        dynasm!(self.code; .arch aarch64;
            mvn x16, X(pc);
            str x16, [x17];
            dmb ish);
        // 写回之后重读表项：其间被撤下或替换就清空这一项再回 Rust，见 LookupCache::forget。
        let done = self.code.new_dynamic_label();
        self.load64(16, leaf);
        dynasm!(self.code; .arch aarch64; ldr x16, [x16]);
        self.load64(17, entry);
        dynasm!(self.code; .arch aarch64; eor x16, x16, x17; cbz x16, =>done);
        let pc = self.exit_pc(target);
        self.lookup_slot(pc);
        let pc = self.exit_pc(target);
        dynasm!(self.code; .arch aarch64;
            eor x16, X(pc), other;
            mvn x16, x16;
            str x16, [x17];
            b =>miss;
            =>done);
    }

    /// 出口目标所在的原生寄存器；Frame 目标先读入 x16。
    fn exit_pc(&mut self, target: ExitTarget) -> u8 {
        if let ExitTarget::Register(register) = target {
            register
        } else {
            self.load64(16, Self::target_offset(target));
            16
        }
    }

    /// 内存中的动态目标：Frame.pc，或保留寄存器的原位。
    fn target_offset(target: ExitTarget) -> u32 {
        match target {
            ExitTarget::Home(register) => Frame::register_offset(register),
            _ => Frame::PC,
        }
    }

    /// x17 = pc 在本线程本 ISA 查找缓存中的项地址；可能改写 x16（pc 可以就是 x16）。
    /// x64/x86 的缓存基址按缓存大小对齐、按字节 PC 索引 16 字节的项，PC 低位直接插入基址。
    fn lookup_slot(&mut self, pc: u8) {
        if self.isa.is_x86_family() {
            self.load64(17, Frame::LOOKUP + 8 * Frame::isa_index(self.isa) as u32);
            dynasm!(self.code; .arch aarch64; bfi x17, X(pc), 4, JumpLayout::LOOKUP_BITS);
            return;
        }
        dynasm!(self.code; .arch aarch64;
            ubfx x16, X(pc), JumpLayout::leaf_shift(self.isa), JumpLayout::LOOKUP_BITS);
        self.load64(17, Frame::LOOKUP + 8 * Frame::isa_index(self.isa) as u32);
        dynasm!(self.code; .arch aarch64; add x17, x17, x16, lsl 4);
    }

    /// x17 = 本 ISA 的跳转表根；执行未带跳转表（根为 0）时转 miss。
    fn table_root(&mut self, miss: DynamicLabel) {
        self.load64(17, Frame::TABLES + 8 * Frame::isa_index(self.isa) as u32);
        dynasm!(self.code; .arch aarch64; cbz x17, =>miss);
    }

    fn emit_branch_exit(&mut self, pc: u64, kind: ExitKind, length: u8) {
        let existing = self.exit_slots.iter().find_map(|labels| match labels.slot {
            SlotKind::Branch { vacant, .. }
                if (labels.isa, labels.pc, labels.kind, labels.length)
                    == (self.isa, pc, kind, length) =>
            {
                Some(vacant)
            }
            _ => None,
        });
        let (vacant, emit_stub) = match existing {
            Some(vacant) => (vacant, false),
            None => (self.code.new_dynamic_label(), true),
        };
        let offset = self.offset();
        dynasm!(self.code; .arch aarch64; b =>vacant);
        self.exit_slots.push(SlotLabels {
            isa: self.isa,
            pc,
            kind,
            length,
            slot: SlotKind::Branch {
                offset,
                vacant,
                emit_stub,
            },
        });
    }

    /// 跨 ISA 直连用的原始数据出口槽：不发射离场桩，目标未准入时由代码区填 0。
    pub(super) fn raw_exit_slot(&mut self, isa: crate::source::Isa, pc: u64) -> DynamicLabel {
        if let Some(slot) = self.exit_slots.iter().find_map(|labels| match labels.slot {
            SlotKind::Data(slot) if (labels.isa, labels.pc) == (isa, pc) => Some(slot),
            _ => None,
        }) {
            return slot;
        }
        let slot = self.code.new_dynamic_label();
        self.exit_slots.push(SlotLabels {
            isa,
            pc,
            kind: ExitKind::Jump,
            length: 0,
            slot: SlotKind::Data(slot),
        });
        slot
    }

    /// 每个分支出口槽的离场桩：转移已经提交，按常数目标写 Frame.pc 与出口类型后回 Rust。
    pub(in crate::backend) fn finish_exit_stubs(&mut self) {
        for index in 0..self.exit_slots.len() {
            let SlotLabels {
                pc,
                kind,
                length,
                slot:
                    SlotKind::Branch {
                        vacant,
                        emit_stub: true,
                        ..
                    },
                ..
            } = self.exit_slots[index]
            else {
                continue;
            };
            self.checkpoint_raw(Pc::TargetConstant(pc), 0, false);
            self.code.dynamic_label(vacant);
            self.finish_transfer(ExitTarget::Constant(pc), None);
            self.leave_chainable(kind, length);
        }
    }

    /// 原始数据出口槽在全部代码与恢复点之后，按 8 字节对齐，产物里为 0。
    pub(in crate::backend) fn finish_exit_slots(&mut self) {
        let labels: Vec<_> = self
            .exit_slots
            .iter()
            .filter_map(|labels| match labels.slot {
                SlotKind::Data(slot) => Some(slot),
                SlotKind::Branch { .. } => None,
            })
            .collect();
        if labels.is_empty() {
            return;
        }
        if !self.offset().is_multiple_of(8) {
            dynasm!(self.code; .arch aarch64; .u32 0);
        }
        for label in labels {
            dynasm!(self.code; .arch aarch64; =>label; .u64 0);
        }
    }

    pub(in crate::backend) fn exit_slot_offsets(&self) -> Result<Vec<ExitSlot>, CompileError> {
        let resolve = |label| {
            self.code
                .labels()
                .resolve_dynamic(label)
                .map(|offset| offset.0 as u32)
                .map_err(|error| CompileError::Relocation(error.to_string()))
        };
        self.exit_slots
            .iter()
            .map(|labels| {
                let (offset, kind) = match labels.slot {
                    SlotKind::Branch { offset, vacant, .. } => (
                        offset,
                        ExitSlotKind::Branch {
                            vacant: resolve(vacant)?,
                        },
                    ),
                    SlotKind::Data(slot) => (resolve(slot)?, ExitSlotKind::Data),
                };
                Ok(ExitSlot {
                    offset,
                    pc: labels.pc,
                    kind,
                    isa: labels.isa,
                })
            })
            .collect()
    }

    /// x16 = pc 的一级索引，x17 = 该级表项；表项为 0 时转 miss。
    fn table_level(&mut self, pc: u8, shift: u32, bits: u32, miss: DynamicLabel) {
        dynasm!(self.code; .arch aarch64;
            ubfx x16, X(pc), shift, bits;
            ldr x17, [x17, x16, lsl 3];
            cbz x17, =>miss);
    }

    fn commit_transfer(&mut self, target: ExitTarget, pending: PendingTransfer) {
        // 一条 ADD 提交弹栈；RET imm16 的大位移先装入 x16（此时只剩 x17 有用）。
        if pending.pop >= 4096 {
            self.constant(16, u64::from(pending.pop));
            if self.isa == crate::source::Isa::X86 {
                dynasm!(self.code; .arch aarch64; add w4, w4, w16);
            } else {
                dynasm!(self.code; .arch aarch64; add x4, x4, x16);
            }
        } else if pending.pop != 0 {
            if self.isa == crate::source::Isa::X86 {
                dynasm!(self.code; .arch aarch64; add w4, w4, pending.pop);
            } else {
                dynasm!(self.code; .arch aarch64; add x4, x4, pending.pop);
            }
        }
        self.checkpoint_raw(target.point(), 0, false);
    }

    /// 回 Rust 前完成转移：规范地址检查、弹栈，再把寄存器或常数目标写入 Frame.pc。
    fn finish_transfer(&mut self, target: ExitTarget, pending: Option<PendingTransfer>) {
        if let Some(pending) = pending {
            let ExitTarget::Register(register) = target else {
                unreachable!("pending x64 transfer has a register target");
            };
            self.checkpoint_raw(Pc::Guest(pending.pc), 0, false);
            if self.isa == crate::source::Isa::X64 {
                self.x64_canonical_register(register, pending.fault);
            }
            self.commit_transfer(target, pending);
        }
        match target {
            ExitTarget::Frame => {}
            ExitTarget::Register(register) => self.store64(register, Frame::PC),
            ExitTarget::Home(register) => {
                self.load64(16, Frame::register_offset(register));
                self.store64(16, Frame::PC);
            }
            ExitTarget::Constant(pc) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
            }
        }
    }

    /// 出口留在末尾的部分，恢复点与出口内转来之处相同：动态目标先查表并写回查找
    /// 缓存，查到就提交转移并跳转；未命中写 Frame 离场。
    pub(in crate::backend) fn finish_cold_exits(&mut self) {
        for exit in std::mem::take(&mut self.cold_exits) {
            self.restore_point(exit.point);
            self.code.dynamic_label(exit.label);
            if !matches!(exit.target, ExitTarget::Constant(_)) {
                let miss = self.code.new_dynamic_label();
                self.table_exit(exit.target, miss);
                if let Some(pending) = exit.pending {
                    self.commit_transfer(exit.target, pending);
                }
                dynasm!(self.code; .arch aarch64; br x17; =>miss);
            }
            self.finish_transfer(exit.target, exit.pending);
            self.leave_chainable(exit.kind, exit.length);
        }
    }

    fn leave_chainable(&mut self, kind: ExitKind, length: u8) {
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        let target = self
            .native
            .as_ref()
            .and_then(|native| native.native_check)
            .unwrap_or(self.stop);
        dynasm!(self.code; .arch aarch64; b =>target);
    }

    fn leave_with(&mut self, kind: ExitKind, length: u8) {
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }

    pub(in crate::backend) fn chain_offset(&self) -> Result<Option<u32>, CompileError> {
        self.native
            .as_ref()
            .map(|native| {
                self.code
                    .labels()
                    .resolve_dynamic(native.entry)
                    .map(|offset| offset.0 as u32)
                    .map_err(|error| CompileError::Relocation(error.to_string()))
            })
            .transpose()
    }

    pub(in crate::backend) fn finish_native(&mut self) {
        let stop = self.stop;
        let host_entry = Frame::ENTRY;
        self.checkpoint_raw(Pc::Exit, 0, false);
        self.code.dynamic_label(stop);
        dynasm!(self.code; .arch aarch64; ldr x17, [x28, host_entry]; br x17);
        if let Some(native_check) = self.native.as_ref().and_then(|native| native.native_check) {
            let interwork = Frame::INTERWORK;
            let offset = Frame::INTERWORK_NATIVE_CHECK;
            self.code.dynamic_label(native_check);
            dynasm!(self.code; .arch aarch64
                ; ldr x17, [x28, interwork]
                ; add x17, x17, offset
                ; br x17
            );
        }
    }
}
