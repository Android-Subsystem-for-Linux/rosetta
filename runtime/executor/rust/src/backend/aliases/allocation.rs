use super::*;

impl Aliases {
    /// 普通 A64 区域里一个保留寄存器或 TLS 至少出现这么多次，才值得在入口装入空闲 GPR：
    /// 入口两条（保存载体、装入值），每个出口两条（写回值、恢复载体）。
    const RESIDENT_USES: usize = 3;

    pub(in crate::backend) fn plan(
        instructions: &[Instruction],
        isa: Isa,
    ) -> Result<Self, CompileError> {
        if isa != Isa::A64 {
            return Ok(Self::default());
        }
        if !instructions.iter().any(|instruction| {
            matches!(
                instruction.operation,
                Operation::ExclusiveLoad { .. } | Operation::ExclusiveLoadPair { .. }
            )
        }) {
            return Ok(Self::resident(instructions));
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
                        | Operation::ExclusiveStorePair { .. }
                        | Operation::Load { .. }
                )
            });
        Ok(Self {
            values,
            saved_gprs: Vec::new(),
            free_gprs: Vec::new(),
            saved_vectors: 0,
            temporary: needs_temporary.then(|| free_vectors.next()).flatten(),
            exclusive: true,
        })
    }

    /// 普通 A64 区域：频繁使用的保留寄存器与 TLS 在整个产物内驻留于本区域未用的 GPR。
    /// 入口可能来自跳转表衔接，载体的 guest 值先存回 Frame；没有空闲 GPR 或使用表
    /// 无法覆盖的操作时保持 Frame 访问。
    fn resident(instructions: &[Instruction]) -> Self {
        let mut gprs = 0u32;
        let mut vectors = 0u32;
        let mut counts: Vec<(Slot, usize)> = Vec::new();
        let mut seen: Vec<Slot> = Vec::new();
        // PLT 入口只经 x16/x17 临时值与 Frame 原位各提交一次，不为它驻留。
        let mut plt = 0;
        for (position, instruction) in instructions.iter().enumerate() {
            if Compiler::a64_plt(instructions, position).is_some() {
                plt = 4;
            }
            let in_plt = plt > 0;
            if in_plt {
                plt -= 1;
            }
            seen.clear();
            if Self::usage_instruction(instruction, &mut gprs, &mut vectors, &mut seen).is_err() {
                return Self::default();
            }
            for &slot in &seen {
                if let Some(entry) = counts.iter_mut().find(|(current, _)| *current == slot) {
                    if !in_plt {
                        entry.1 += 1;
                    }
                } else {
                    counts.push((slot, usize::from(!in_plt)));
                }
            }
        }
        counts.retain(|(_, count)| *count >= Self::RESIDENT_USES);
        counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let mut free: Vec<u8> = (0..31u8)
            .filter(|index| !Compiler::reserved(*index) && gprs & (1 << index) == 0)
            .collect();
        let take = counts.len().min(free.len());
        let values = counts
            .into_iter()
            .zip(free.drain(..take))
            .map(|((slot, _), index)| (slot, Place::Gpr(index)))
            .collect();
        Self {
            values,
            saved_gprs: Vec::new(),
            free_gprs: free,
            saved_vectors: 0,
            temporary: None,
            exclusive: false,
        }
    }

    /// 为 A64 独占区 Soft-MMU 预解基址额外分配一个空闲载体（优先空闲 GPR，否则空闲 Q lane）。
    pub(in crate::backend) fn allocate_exclusive_carrier(
        &mut self,
        instructions: &[Instruction],
    ) -> Option<Place> {
        let (gprs, vectors, _) = Self::usage(instructions).ok()?;
        let mut used_gprs = gprs;
        let mut used_vectors = vectors | self.saved_vectors;
        if let Some(temp) = self.temporary {
            used_vectors |= 1 << temp;
        }
        for (_, place) in &self.values {
            match *place {
                Place::Gpr(index) => used_gprs |= 1 << index,
                Place::Lane { vector, .. } => used_vectors |= 1 << vector,
            }
        }
        for &index in &self.saved_gprs {
            used_gprs |= 1 << index;
        }
        if let Some(gpr) =
            (0..31u8).find(|index| !Compiler::reserved(*index) && used_gprs & (1 << index) == 0)
        {
            self.saved_gprs.push(gpr);
            return Some(Place::Gpr(gpr));
        }
        if let Some(vector) = (0..32u8).find(|index| used_vectors & (1 << index) == 0) {
            self.saved_vectors |= 1 << vector;
            return Some(Place::Lane { vector, lane: 0 });
        }
        None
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
