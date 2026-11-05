//! 已知 callee 的真实 LR 和返回目标守卫；标签只活到一次冷编译结束。
use super::{CompileError, Compiler, Frame, Layout, Location, Pc, Register, Value};
use crate::recovery::Binding;
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};
use std::{collections::BTreeMap, ops::Range};

#[cfg(test)]
mod tests;

pub(in crate::backend) struct ReturnLabels {
    targets: Vec<(u64, DynamicLabel)>,
    dispatch: Option<DynamicLabel>,
}

impl ReturnLabels {
    pub(in crate::backend) fn new(
        continuations: &[u64],
        labels: &BTreeMap<u64, DynamicLabel>,
        code: &mut VecAssembler<Aarch64Relocation>,
    ) -> Self {
        Self {
            targets: continuations.iter().map(|pc| (*pc, labels[pc])).collect(),
            dispatch: (continuations.len() > 1).then(|| code.new_dynamic_label()),
        }
    }

    pub(super) fn contains(&self, pc: u64) -> bool {
        self.targets
            .binary_search_by_key(&pc, |target| target.0)
            .is_ok()
    }
}

impl Compiler {
    pub(super) fn local_call(
        &mut self,
        instruction: &crate::ir::Instruction,
        pc: u64,
        label: DynamicLabel,
    ) {
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(30),
                location: Location::GuestPc(instruction.next_pc()),
            }],
            ..Layout::default()
        });
        // BL has no memory effect: recovery may complete it before any MOVK,
        // using the full logical target and LR rather than a partial constant.
        self.checkpoint(Pc::Guest(pc), layout, false);
        self.guest_constant(30, instruction.next_pc());
        dynasm!(self.code; .arch aarch64; b =>label);
    }

    pub(super) fn local_return(&mut self, target: Value) -> Result<bool, CompileError> {
        let count = self.local_returns.targets.len();
        if count == 0 {
            return Ok(false);
        }
        let actual = self.read(target, 16)?;
        if count == 1 {
            let (pc, label) = self.local_returns.targets[0];
            self.guest_constant(17, pc);
            self.code.push_u32(0xca11_0011 | (u32::from(actual) << 5)); // EOR X17,Xactual,X17.
            self.zero_condition(17, true, false, label);
            return Ok(false); // The original Return exit is the miss path.
        }
        self.store64(actual, Frame::PC);
        // The real RET has now committed. Shared code must recover this actual
        // target, never a selected call site's original RET PC.
        self.checkpoint(Pc::Target, 0, false);
        let label = self
            .local_returns
            .dispatch
            .expect("multiple return targets");
        dynasm!(self.code; .arch aarch64; b =>label);
        Ok(true)
    }

    pub(in crate::backend) fn finish_returns(&mut self) {
        let Some(dispatch) = self.local_returns.dispatch else {
            return;
        };
        let miss = self.code.new_dynamic_label();
        self.checkpoint(Pc::Target, 0, false);
        self.code.dynamic_label(dispatch);
        self.load64(16, Frame::PC);
        self.return_tree(0..self.local_returns.targets.len(), miss);
        self.code.dynamic_label(miss);
        self.exit_saved(
            crate::ir::ExitKind::Return,
            4,
            super::ExitTarget::Frame,
            None,
        );
    }

    fn return_tree(&mut self, range: Range<usize>, miss: DynamicLabel) {
        let (first, label) = self.local_returns.targets[range.start];
        if range.len() == 1 {
            self.guest_constant(17, first);
            dynasm!(self.code; .arch aarch64; eor x17, x16, x17);
            self.zero_condition(17, true, false, label);
            dynasm!(self.code; .arch aarch64; b =>miss);
            return;
        }
        let last = self.local_returns.targets[range.end - 1].0;
        let bit = (63 - (first ^ last).leading_zeros()) as u8;
        let split = range.start
            + self.local_returns.targets[range.clone()]
                .partition_point(|target| target.0 & (1u64 << bit) == 0);
        let high = self.code.new_dynamic_label();
        self.conditional_branch(
            super::range::ConditionalBranch::Bit {
                register: 16,
                bit,
                nonzero: true,
            },
            high,
        );
        self.return_tree(range.start..split, miss);
        self.code.dynamic_label(high);
        self.return_tree(split..range.end, miss);
    }
}
