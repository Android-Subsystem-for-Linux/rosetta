use super::*;
use crate::recovery::{Binding, Pc};

impl Compiler {
    fn vector_memory(&mut self, vector: u8, load: bool) {
        let offset = Frame::Q + u32::from(vector) * 16;
        self.code.push_u32(
            if load { 0x3dc0_0000 } else { 0x3d80_0000 }
                | ((offset / 16) << 10)
                | (28 << 5)
                | u32::from(vector),
        );
    }

    pub(in crate::backend) fn enter_aliases(&mut self, pc: u64) -> Result<(), CompileError> {
        let values = self.aliases.values.clone();
        let mut vectors = self.aliases.temporary.map_or(0, |index| 1 << index);
        for (_, place) in &values {
            if let Place::Lane { vector, .. } = place {
                vectors |= 1 << vector;
            }
        }
        let mut layout = Layout::default();
        // 独占区域只从 Rust 入场，现场刚从完整 Frame 装入，载体的 canonical home 已正确。
        // 普通区域可经跳转表衔接进入，载体的 guest 值此时只在硬件里，先存回 Frame。
        for vector in 0..32u8 {
            if vectors & (1 << vector) != 0 {
                layout.saved_vectors |= 1 << vector;
                let id = self.raw_layout(layout.clone());
                self.checkpoint_raw(Pc::Guest(pc), id, false);
            }
        }
        for (slot, place) in values {
            if let Place::Gpr(index) = place {
                if !self.aliases.exclusive {
                    self.store64(index, Frame::register_offset(index));
                }
                layout.bindings.push(Binding {
                    register: Register::Gpr(index),
                    location: Location::Frame(Register::Gpr(index)),
                });
                let id = self.raw_layout(layout.clone());
                self.checkpoint_raw(Pc::Guest(pc), id, false);
            }
            let target = if let Place::Gpr(index) = place {
                index
            } else {
                16
            };
            self.load64(target, slot.home()?);
            if let Place::Lane { vector, lane } = place {
                self.lane_write(vector, lane, target);
            }
            slot.bind(&mut layout, place.location());
            let id = self.raw_layout(layout.clone());
            self.checkpoint_raw(Pc::Guest(pc), id, false);
        }
        for index in self.aliases.saved_gprs.clone() {
            self.store64(index, Frame::register_offset(index));
            layout.bindings.push(Binding {
                register: Register::Gpr(index),
                location: Location::Frame(Register::Gpr(index)),
            });
            let id = self.raw_layout(layout.clone());
            self.checkpoint_raw(Pc::Guest(pc), id, false);
        }
        self.recovery_base = layout;
        self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
        Ok(())
    }

    pub(in crate::backend) fn leave_aliases(&mut self) {
        let values = self.aliases.values.clone();
        let mut layout = self.recovery_base.clone();
        let pc = self.active_pc;
        for &(slot, place) in &values {
            let source = self.read_place(place, 16);
            self.store64(source, slot.home().expect("planned alias home"));
            match slot {
                Slot::Register(register) => slot.bind(&mut layout, Location::Frame(register)),
                Slot::Tls(slot) => layout.tls.retain(|(current, _)| *current != slot),
            }
            let id = self.raw_layout(layout.clone());
            self.checkpoint_raw(pc, id, false);
        }
        // All virtual values have canonical homes before restoring their carriers.
        for (_, place) in values {
            if let Place::Gpr(index) = place {
                self.load64(index, Frame::register_offset(index));
                let id = self.raw_layout(layout.clone());
                self.checkpoint_raw(pc, id, false);
            }
        }
        for index in self.aliases.saved_gprs.clone() {
            self.load64(index, Frame::register_offset(index));
            let id = self.raw_layout(layout.clone());
            self.checkpoint_raw(pc, id, false);
        }
        for vector in 0..32u8 {
            if layout.saved_vectors & (1 << vector) != 0 {
                self.vector_memory(vector, true);
                layout.saved_vectors &= !(1 << vector);
                let id = self.raw_layout(layout.clone());
                self.checkpoint_raw(pc, id, false);
            }
        }
    }

    pub(in crate::backend) fn preserve_temporary(
        &mut self,
        index: u8,
        lane: u8,
    ) -> Result<Location, CompileError> {
        if let Some(vector) = self.aliases.temporary {
            self.lane_write(vector, lane, index);
            Ok(Location::VectorLane { vector, lane })
        } else if !self.aliases.exclusive {
            self.store64(index, Frame::register_offset(index));
            Ok(Location::Frame(Register::Gpr(index)))
        } else {
            Err(CompileError::Unsupported(
                "exclusive temporary register pressure",
            ))
        }
    }

    pub(in crate::backend) fn restore_temporary(&mut self, index: u8, location: Location) {
        match location {
            Location::VectorLane { vector, lane } => self.lane_read(vector, lane, index),
            Location::Frame(register) => {
                self.load64(index, Self::home(register).expect("temporary home"))
            }
            _ => unreachable!("temporary save location"),
        }
    }
}
