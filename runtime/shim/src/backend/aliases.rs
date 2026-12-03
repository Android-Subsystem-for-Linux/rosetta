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
    }
}
