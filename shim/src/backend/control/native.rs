//! 跨产物出口的内联查表；只保存相对标签，不持运行时指针。常数目标的叶槽
//! 地址放在产物末尾的字面量里，由发布进执行映射时填入。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use crate::{
    backend::{CompileError, Compiler, ExitSlot},
    ir::ExitKind,
    recovery::Pc,
    source::Isa,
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
}

impl NativeLabels {
    pub(in crate::backend) fn new(code: &mut VecAssembler<Aarch64Relocation>) -> Self {
        Self {
            entry: code.new_dynamic_label(),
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
}

impl ExitTarget {
    pub(in crate::backend) fn point(self) -> Pc {
        match self {
            Self::Frame => Pc::Target,
            Self::Register(register) => Pc::TargetRegister(register),
            Self::Constant(pc) => Pc::TargetConstant(pc),
        }
    }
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
    /// 寄存器，只用 x16/x17。常数目标从字面量取叶槽地址后读一次（对应 Box64
    /// jump_to_next 的 TABLE64 槽）；其余目标按本 ISA 的 Frame.tables 根两级查表，
    /// 根为 0 时未命中。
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
        if self.isa == Isa::X64 && self.x64_deferred_dirty {
            // 目标产物从入口起认为 Frame.deferred 与 x19–x22 相同。
            let offset = Frame::DEFERRED as i32;
            dynasm!(self.code; .arch aarch64;
                stp x19, x20, [x28, offset];
                stp x21, x22, [x28, offset + 16]
            );
        }
        let miss = self.code.new_dynamic_label();
        match target {
            ExitTarget::Constant(pc) if pc >> JumpLayout::GUEST_BITS == 0 => {
                let slot = self.exit_slot(pc);
                dynasm!(self.code; .arch aarch64;
                    ldr x16, =>slot;
                    ldr x17, [x16];
                    cbz x17, =>miss);
            }
            ExitTarget::Constant(_) => dynasm!(self.code; .arch aarch64; b =>miss),
            ExitTarget::Register(register) => {
                self.table_root(miss);
                dynasm!(self.code; .arch aarch64;
                    lsr x16, X(register), JumpLayout::GUEST_BITS;
                    cbnz x16, =>miss);
                self.table_level(
                    register,
                    JumpLayout::ROOT_SHIFT,
                    JumpLayout::ROOT_BITS,
                    miss,
                );
                self.table_level(
                    register,
                    JumpLayout::leaf_shift(self.isa),
                    JumpLayout::leaf_bits(self.isa),
                    miss,
                );
            }
            ExitTarget::Frame => {
                self.table_root(miss);
                // Frame.pc 每级重读：x16/x17 之外没有可用的原生寄存器。
                self.load64(16, Frame::PC);
                dynasm!(self.code; .arch aarch64;
                    lsr x16, x16, JumpLayout::GUEST_BITS;
                    cbnz x16, =>miss);
                self.load64(16, Frame::PC);
                self.table_level(16, JumpLayout::ROOT_SHIFT, JumpLayout::ROOT_BITS, miss);
                self.load64(16, Frame::PC);
                self.table_level(
                    16,
                    JumpLayout::leaf_shift(self.isa),
                    JumpLayout::leaf_bits(self.isa),
                    miss,
                );
            }
        }
        if let Some(pending) = pending {
            self.commit_transfer(target, pending);
        }
        dynasm!(self.code; .arch aarch64; br x17; =>miss);
        self.finish_transfer(target, pending);
        self.leave_with(kind, length);
    }

    /// x17 = 本 ISA 的跳转表根；执行未带跳转表（根为 0）时转 miss。
    fn table_root(&mut self, miss: DynamicLabel) {
        self.load64(17, Frame::TABLES + 8 * Frame::isa_index(self.isa) as u32);
        dynasm!(self.code; .arch aarch64; cbz x17, =>miss);
    }

    fn exit_slot(&mut self, pc: u64) -> DynamicLabel {
        if let Some(&(_, label)) = self.exit_slots.iter().find(|(target, _)| *target == pc) {
            return label;
        }
        let label = self.code.new_dynamic_label();
        self.exit_slots.push((pc, label));
        label
    }

    /// 叶槽字面量在全部代码与恢复点之后，按 8 字节对齐，产物里为 0。
    pub(in crate::backend) fn finish_exit_slots(&mut self) {
        if self.exit_slots.is_empty() {
            return;
        }
        if !self.offset().is_multiple_of(8) {
            dynasm!(self.code; .arch aarch64; .u32 0);
        }
        let labels: Vec<_> = self.exit_slots.iter().map(|&(_, label)| label).collect();
        for label in labels {
            dynasm!(self.code; .arch aarch64; =>label; .u64 0);
        }
    }

    pub(in crate::backend) fn exit_slot_offsets(&self) -> Result<Vec<ExitSlot>, CompileError> {
        self.exit_slots
            .iter()
            .map(|&(pc, label)| {
                self.code
                    .labels()
                    .resolve_dynamic(label)
                    .map(|offset| ExitSlot {
                        offset: offset.0 as u32,
                        pc,
                    })
                    .map_err(|error| CompileError::Relocation(error.to_string()))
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
            dynasm!(self.code; .arch aarch64; add x4, x4, x16);
        } else if pending.pop != 0 {
            dynasm!(self.code; .arch aarch64; add x4, x4, pending.pop);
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
            self.x64_canonical_register(register, pending.fault);
            self.commit_transfer(target, pending);
        }
        match target {
            ExitTarget::Frame => {}
            ExitTarget::Register(register) => self.store64(register, Frame::PC),
            ExitTarget::Constant(pc) => {
                self.guest_constant(16, pc);
                self.store64(16, Frame::PC);
            }
        }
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
    }
}
