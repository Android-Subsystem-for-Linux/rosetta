//! 跨产物出口的内联查表；只保存相对标签，不持运行时指针。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use crate::{
    backend::{CompileError, Compiler},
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

impl Compiler {
    /// 可衔接的出口：目标已写入 Frame.pc（target 为编译期已知时同值），
    /// 规范现场已恢复。按本 ISA 的 Frame.tables 根两级查表，命中直接跳到目标
    /// 入口；未命中或根为 0 时才写出口类型回 Rust。全程不改写 NZCV 与向量寄存器，
    /// 只用 x16/x17。对应 Box64 jump_to_next 的跳转表查找。
    pub(super) fn native_exit(&mut self, kind: ExitKind, length: u8, target: Option<u64>) {
        let chainable = self.native.is_some()
            && matches!(
                kind,
                ExitKind::Jump | ExitKind::Call | ExitKind::Return | ExitKind::Fallthrough
            );
        if !chainable {
            self.constant(17, kind.encode(length));
            self.store64(17, Frame::EXIT);
            let stop = self.stop;
            dynasm!(self.code; .arch aarch64; b =>stop);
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
        self.load64(17, Frame::TABLES + 8 * Frame::isa_index(self.isa) as u32);
        dynasm!(self.code; .arch aarch64; cbz x17, =>miss);
        match target {
            Some(pc) if pc >> JumpLayout::GUEST_BITS == 0 => {
                self.constant(16, JumpLayout::root_index(pc) as u64 * 8);
                dynasm!(self.code; .arch aarch64; ldr x17, [x17, x16]; cbz x17, =>miss);
                self.constant(16, JumpLayout::leaf_index(self.isa, pc) as u64 * 8);
                dynasm!(self.code; .arch aarch64; ldr x17, [x17, x16]; cbz x17, =>miss);
            }
            Some(_) => dynasm!(self.code; .arch aarch64; b =>miss),
            None => {
                let (guest, root_shift, root_bits) = (
                    JumpLayout::GUEST_BITS,
                    JumpLayout::ROOT_SHIFT,
                    JumpLayout::ROOT_BITS,
                );
                let (leaf_shift, leaf_bits) = (
                    JumpLayout::leaf_shift(self.isa),
                    JumpLayout::leaf_bits(self.isa),
                );
                // x64 的 x23 在出口是空闲 scratch：PC 只读一次，x16 作索引。
                // A64 的 x23 是 guest 寄存器，仍需逐段重读 Frame.pc。
                let pc = if self.isa == Isa::X64 { 23 } else { 16 };
                self.load64(pc, Frame::PC);
                dynasm!(self.code; .arch aarch64; lsr x16, X(pc), guest; cbnz x16, =>miss);
                if self.isa == Isa::A64 {
                    self.load64(16, Frame::PC);
                }
                dynasm!(self.code; .arch aarch64;
                    ubfx x16, X(pc), root_shift, root_bits;
                    ldr x17, [x17, x16, lsl 3]; cbz x17, =>miss);
                if self.isa == Isa::A64 {
                    self.load64(16, Frame::PC);
                }
                dynasm!(self.code; .arch aarch64;
                    ubfx x16, X(pc), leaf_shift, leaf_bits;
                    ldr x17, [x17, x16, lsl 3]; cbz x17, =>miss);
            }
        }
        dynasm!(self.code; .arch aarch64; br x17; =>miss);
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
