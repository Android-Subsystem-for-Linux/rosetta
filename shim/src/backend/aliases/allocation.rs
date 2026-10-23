use super::*;

impl Aliases {
    pub(in crate::backend) fn plan(
        instructions: &[Instruction],
        isa: Isa,
    ) -> Result<Self, CompileError> {
        if isa != Isa::A64
            || !instructions
                .iter()
                .any(|instruction| matches!(instruction.operation, Operation::ExclusiveLoad { .. }))
        {
            return Ok(Self::default());
        }
        let (gprs, vectors, slots) = Self::usage(instructions)?;
        let mut free_gprs =
            (0..31u8).filter(|index| !Compiler::reserved(*index) && gprs & (1 << index) == 0);
        let mut free_vectors = (0..32u8).filter(|index| vectors & (1 << index) == 0);
        let mut values = Vec::new();
        let mut bank = None;
        let mut next_lane = 0;
        for slot in slots {
            let place = if let Some(index) = free_gprs.next() {
                Place::Gpr(index)
            } else {
                if bank.is_none() || next_lane == 2 {
                    bank = Some(free_vectors.next().ok_or(CompileError::Unsupported(
                        "exclusive region register pressure",
                    ))?);
                    next_lane = 0;
                }
                let place = Place::Lane {
                    vector: bank.expect("allocated vector"),
                    lane: next_lane,
                };
                next_lane += 1;
                place
            };
            values.push((slot, place));
        }
        // 只有实际借位才保存 Q；每个元素的 canonical home 仍是 Frame 原位置。
        // 一个空闲 Q 的两个 lane 供单条 native/pair 操作暂借 GPR。
        let needs_temporary = values
            .iter()
            .any(|(_, place)| matches!(place, Place::Lane { .. }))
            || instructions.iter().any(|instruction| {
                matches!(
                    instruction.operation,
                    Operation::LoadPair { .. }
                        | Operation::StorePair { .. }
                        | Operation::Load { .. }
                )
            });
        Ok(Self {
            values,
            temporary: needs_temporary.then(|| free_vectors.next()).flatten(),
            exclusive: true,
        })
    }
}

impl Compiler {
    pub(in crate::backend) fn read_tls(&mut self, slot: Tls, scratch: u8) -> u8 {
        if let Some(place) = self.aliases.get(Slot::Tls(slot)) {
            self.read_place(place, scratch)
        } else {
            self.load64(scratch, Frame::TLS + slot as u32 * 8);
            scratch
        }
    }

    pub(in crate::backend) fn write_tls(&mut self, slot: Tls, source: u8) {
        if let Some(place) = self.aliases.get(Slot::Tls(slot)) {
            self.write_place(place, source, Width::Double);
        } else {
            self.store64(source, Frame::TLS + slot as u32 * 8);
        }
    }

    pub(in crate::backend) fn aliased(&self, register: Register) -> Option<Place> {
        self.aliases.get(Slot::Register(register))
    }

    pub(in crate::backend) fn lane_read(&mut self, vector: u8, lane: u8, destination: u8) {
        self.code.push_u32(
            0x4e08_3c00
                | (u32::from(lane) << 20)
                | (u32::from(vector) << 5)
                | u32::from(destination),
        );
    }

    pub(in crate::backend) fn lane_write(&mut self, vector: u8, lane: u8, source: u8) {
        self.code.push_u32(
            0x4e08_1c00 | (u32::from(lane) << 20) | (u32::from(source) << 5) | u32::from(vector),
        );
    }

    pub(in crate::backend) fn read_place(&mut self, place: Place, scratch: u8) -> u8 {
        match place {
            Place::Gpr(index) => index,
            Place::Lane { vector, lane } => {
                self.lane_read(vector, lane, scratch);
                scratch
            }
        }
    }

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    pub(in crate::backend) fn write_place(&mut self, place: Place, source: u8, width: Width) {
        use dynasm::dynasm;
        match place {
            Place::Gpr(index) => match width {
                Width::Double if index == source => (),
                Width::Double => dynasm!(self.code; .arch aarch64; mov X(index), X(source)),
                _ => dynasm!(self.code; .arch aarch64; mov W(index), W(source)),
            },
            Place::Lane { vector, lane } => {
                if width != Width::Double {
                    dynasm!(self.code; .arch aarch64; mov w17, W(source));
                    self.lane_write(vector, lane, 17);
                } else {
                    self.lane_write(vector, lane, source);
                }
            }
        }
    }
}
