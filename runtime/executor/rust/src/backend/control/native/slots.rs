//! 常数目标出口槽（原地 `B` / `BL` 指令与跨 ISA 8 字节数据槽）的发射、离场桩与偏移解析。
use super::ExitTarget;
use crate::{
    backend::{CompileError, Compiler, ExitSlot, artifact::ExitSlotKind},
    ir::ExitKind,
    recovery::Pc,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

enum SlotKind {
    Branch {
        offset: u32,
        vacant: DynamicLabel,
        emit_stub: bool,
    },
    Call {
        offset: u32,
        vacant: DynamicLabel,
        emit_stub: bool,
    },
    Data(DynamicLabel),
}

/// 一个常数出口槽：
/// - `Branch`：出口原地的 4 字节 `B` 指令，未准入时跳向产物末尾离场桩；
/// - `Call`：x86/x64 `CALL` 出口原地的 4 字节 `BL` 指令，未准入时调向产物末尾离场桩；
/// - `Data`：产物末尾 8 字节数据槽（跨 ISA `ldr x24, =>slot` 读取），未准入时写 0，不发射离场桩。
pub(in crate::backend) struct SlotLabels {
    isa: crate::source::Isa,
    pc: u64,
    kind: ExitKind,
    length: u8,
    slot: SlotKind,
}

impl Compiler {
    pub(super) fn emit_branch_exit(&mut self, pc: u64, kind: ExitKind, length: u8) {
        self.emit_jump_exit(pc, kind, length, false);
    }

    pub(super) fn emit_call_exit(&mut self, pc: u64, kind: ExitKind, length: u8) {
        self.emit_jump_exit(pc, kind, length, true);
    }

    fn emit_jump_exit(&mut self, pc: u64, kind: ExitKind, length: u8, is_call: bool) {
        let existing = self.exit_slots.iter().find_map(|labels| match labels.slot {
            SlotKind::Branch { vacant, .. } | SlotKind::Call { vacant, .. }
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
        let slot = if is_call {
            dynasm!(self.code; .arch aarch64; bl =>vacant);
            SlotKind::Call {
                offset,
                vacant,
                emit_stub,
            }
        } else {
            dynasm!(self.code; .arch aarch64; b =>vacant);
            SlotKind::Branch {
                offset,
                vacant,
                emit_stub,
            }
        };
        self.exit_slots.push(SlotLabels {
            isa: self.isa,
            pc,
            kind,
            length,
            slot,
        });
    }

    /// 跨 ISA 直连用的原始数据出口槽：不发射离场桩，目标未准入时由代码区填 0。
    pub(in crate::backend::control) fn raw_exit_slot(
        &mut self,
        isa: crate::source::Isa,
        pc: u64,
    ) -> DynamicLabel {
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

    /// 每个分支/调用出口槽的离场桩：转移已经提交，按常数目标写 Frame.pc 与出口类型后回 Rust。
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
                    }
                    | SlotKind::Call {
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
                SlotKind::Branch { .. } | SlotKind::Call { .. } => None,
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
                    SlotKind::Call { offset, vacant, .. } => (
                        offset,
                        ExitSlotKind::Call {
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
}
