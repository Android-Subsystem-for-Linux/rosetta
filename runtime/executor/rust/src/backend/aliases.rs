//! A64 产物的编译期寄存器计划：独占区域与驻留的保留寄存器；运行期只有现有 Frame 与真实寄存器。
mod allocation;
mod lifecycle;
mod usage;

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Layout, Location},
    source::Isa,
    state::Frame,
};
use dynasmrt::DynasmApi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Register(Register),
    Tls(Tls),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Gpr(u8),
    Lane { vector: u8, lane: u8 },
}

#[derive(Clone, Default)]
pub(super) struct Aliases {
    values: Vec<(Slot, Place)>,
    /// 供 A64 影子借用的区域空闲 GPR：入口存回 Frame、出口恢复，不承载逻辑保留寄存器。
    saved_gprs: Vec<u8>,
    /// 非排他 A64 区域在 `values` 分配完毕后剩余的完全未使用 GPR。
    free_gprs: Vec<u8>,
    /// 供 Soft-MMU 独占预解等额外借用的 Q 向量位图（入口保存标记，出口从 Frame 恢复）。
    saved_vectors: u32,
    temporary: Option<u8>,
    exclusive: bool,
}

impl Slot {
    fn home(self) -> Result<u32, CompileError> {
        match self {
            Self::Register(register) => Compiler::home(register),
            Self::Tls(slot) => Ok(Frame::TLS + slot as u32 * 8),
        }
    }

    fn bind(self, layout: &mut Layout, location: Location) {
        match self {
            Self::Register(register) => {
                layout
                    .bindings
                    .retain(|binding| binding.register != register);
                layout
                    .bindings
                    .push(crate::recovery::Binding { register, location });
            }
            Self::Tls(slot) => {
                layout.tls.retain(|(existing, _)| *existing != slot);
                layout.tls.push((slot, location));
            }
        }
    }
}

impl Place {
    fn location(self) -> Location {
        match self {
            Self::Gpr(index) => Location::Hardware(index),
            Self::Lane { vector, lane } => Location::VectorLane { vector, lane },
        }
    }
}

impl Aliases {
    pub(in crate::backend) fn is_exclusive(&self) -> bool {
        self.exclusive
    }

    fn get(&self, slot: Slot) -> Option<Place> {
        self.values
            .iter()
            .find_map(|(current, place)| (*current == slot).then_some(*place))
    }

    pub(super) fn occupied(&self, index: u8) -> bool {
        self.values
            .iter()
            .any(|(_, place)| *place == Place::Gpr(index))
            || self.saved_gprs.contains(&index)
    }

    pub(in crate::backend) fn free_gprs(&self) -> &[u8] {
        &self.free_gprs
    }

    pub(in crate::backend) fn claim_saved_gprs(&mut self, gprs: impl IntoIterator<Item = u8>) {
        for gpr in gprs {
            if !self.saved_gprs.contains(&gpr) {
                self.saved_gprs.push(gpr);
            }
        }
    }

    pub(in crate::backend) fn without_saved_gprs(mut self) -> Self {
        self.saved_gprs.clear();
        self
    }

    /// 供 `Shadows` 在构造前按与 `Compiler::hardware_register` 一致的规则映射逻辑 GPR。
    pub(in crate::backend) fn hardware_gpr(&self, register: Register) -> Option<u8> {
        match (register, self.get(Slot::Register(register))) {
            (_, Some(Place::Gpr(index))) => Some(index),
            (Register::Gpr(index), None)
                if index < 31 && !Compiler::reserved(index) && !self.occupied(index) =>
            {
                Some(index)
            }
            _ => None,
        }
    }
}
