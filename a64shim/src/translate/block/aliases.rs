//! 引擎寄存器 x16/x17/x28 与同名 guest 寄存器的块级重命名。
#![forbid(unsafe_code)]

use super::*;

/// 对块里出现的引擎寄存器一次性重命名。被替代的普通寄存器在块首落
/// 私有槽,块尾恢复;没有用到引擎寄存器的块不产生保存/恢复指令。
#[derive(Clone)]
pub(super) struct Aliases {
    pub(super) writes: RegSet,
    pub(super) map: [Reg; 32],
    pub(super) pairs: Vec<(Reg, Reg)>,
    pub(super) tls: Option<Reg>,
    pub(super) vectors: Option<[u8; 4]>,
    pub(super) window: Option<ValueLocation>,
    pub(super) literal_base: Option<(Reg, u64)>,
    pub(super) mapped_base: Option<Reg>,
}

impl Aliases {
    pub(super) fn allocate(
        touches: RegSet,
        instructions: &[Decoded],
    ) -> Result<Self, CompileError> {
        match Self::allocate_gpr(touches, instructions, true) {
            Ok(aliases) => Ok(aliases),
            Err(CompileError::Registers) => Self::allocate_vectors(instructions),
            Err(error) => Err(error),
        }
    }
    pub(super) fn allocate_gpr(
        touches: RegSet,
        instructions: &[Decoded],
        block_scope: bool,
    ) -> Result<Self, CompileError> {
        let mut map = rename::identity();
        let mut pairs = Vec::new();
        let mut available: Vec<Reg> = (0..31)
            .filter_map(Reg::new)
            .filter(|r| !touches.contains(*r) && !ENGINE_REGS.contains(r) && r.index() != 18)
            .collect();
        // CASP 的寄存器对必须作为一组分配,不能把两个元素拆开。
        let mut paired = Vec::new();
        for i in instructions {
            if let Some(instruction) = &i.instruction {
                for operand in instruction.operands {
                    if let yaxpeax_arm::armv8::a64::Operand::RegisterPair(_, n) = operand
                        && n < 30
                        && (ENGINE_REGS
                            .iter()
                            .any(|r| r.index() == n as u8 || r.index() == n as u8 + 1))
                        && !paired.contains(&(n as u8))
                    {
                        paired.push(n as u8);
                    }
                }
            }
        }
        for first in paired {
            let position = available
                .iter()
                .position(|r| {
                    r.index() & 1 == 0
                        && available.contains(&Reg::new(r.index() + 1).expect("连续对"))
                })
                .ok_or(CompileError::Registers)?;
            let a = available.remove(position);
            let b = Reg::new(a.index() + 1).expect("连续对");
            available.retain(|r| *r != b);
            for (guest, native) in [
                (Reg::new(first).expect("CASP 首寄存器"), a),
                (Reg::new(first + 1).expect("CASP 次寄存器"), b),
            ] {
                map[guest.index() as usize] = native;
                pairs.push((guest, native));
            }
        }
        for guest in ENGINE_REGS {
            if touches.contains(guest) && map[guest.index() as usize] == guest {
                let native = available.pop().ok_or(CompileError::Registers)?;
                map[guest.index() as usize] = native;
                pairs.push((guest, native));
            }
        }
        let exclusive = block_scope && instructions.iter().any(|instruction|
            matches!(instruction.action, Action::Memory(memory) if memory.atomic == Atomic::LoadExclusive));
        let needs_tls = exclusive
            && instructions.iter().any(|instruction| {
                matches!(
                    instruction.action,
                    Action::TpidrRead(_) | Action::TpidrWrite(_)
                )
            });
        let tls = if needs_tls {
            Some(available.pop().ok_or(CompileError::Registers)?)
        } else {
            None
        };
        let chase = block_scope
            && instructions.first().is_some_and(|first| {
                is_self_loop(GuestPc(first.pc), instructions)
                    && instructions.iter().any(Decoded::is_pointer_chase)
            });
        let memory_bases = instructions
            .iter()
            .fold(RegSet::default(), |mut bases, instruction| {
                if let Action::Memory(memory) = instruction.action
                    && let Base::Gpr(base) = memory.base
                {
                    bases.insert(base);
                }
                bases
            });
        let window = if exclusive || chase {
            Some(ValueLocation::Hardware(
                available.pop().ok_or(CompileError::Registers)?,
            ))
        } else if block_scope && memory_bases.bits().count_ones() >= 3 {
            available.pop().map(ValueLocation::Hardware)
        } else {
            None
        };
        let literal_base = if block_scope {
            let mut pages = BTreeMap::<u64, usize>::new();
            for instruction in instructions {
                if let Action::Literal { address, bytes, .. } = instruction.action
                    && address.is_multiple_of(u64::from(bytes))
                {
                    *pages.entry(address & !4095).or_default() += 1;
                }
            }
            pages
                .into_iter()
                .max_by_key(|(page, count)| (*count, std::cmp::Reverse(*page)))
                .filter(|(_, count)| *count >= 4)
                .and_then(|(page, _)| available.pop().map(|reg| (reg, page)))
        } else {
            None
        };
        Ok(Self {
            writes: instructions
                .iter()
                .fold(RegSet::default(), |writes, instruction| {
                    writes.union(instruction.writes)
                }),
            map,
            pairs,
            tls,
            vectors: None,
            window,
            literal_base,
            mapped_base: block_scope
                .then(|| Self::mapped_base(instructions))
                .flatten(),
        })
    }
    /// 在整个别名作用域维持 p = B + g (mod 2^64)。只接受可逐条证明
    /// 保持此关系的地址读写、无标志的自增减与64位 MOV；其他数值用途拒绝。
    fn mapped_base(instructions: &[Decoded]) -> Option<Reg> {
        if instructions.iter().any(|instruction| {
            matches!(instruction.action, Action::Memory(memory) if memory.atomic != Atomic::None)
        }) {
            return None;
        }
        let looping = instructions
            .first()
            .is_some_and(|first| is_self_loop(GuestPc(first.pc), instructions));
        let mut candidates = [0_usize; 31];
        let mut bases = RegSet::default();
        for instruction in instructions {
            if let Action::Memory(memory) = instruction.action
                && let Base::Gpr(base) = memory.base
            {
                bases.insert(base);
                if memory.writeback != Writeback::None {
                    candidates[base.index() as usize] += 1;
                }
            }
            if matches!(instruction.action, Action::Verbatim)
                && let Some(base) = Reg::new((instruction.word & 31) as u8)
                && base != Reg::ZERO
                && Self::address_update(instruction.word, base)
            {
                candidates[base.index() as usize] += 1;
            }
        }
        candidates
            .into_iter()
            .enumerate()
            .filter(|(index, count)| {
                bases.contains(Reg::new(*index as u8).unwrap())
                    && *count >= if looping { 1 } else { 2 }
            })
            .map(|(index, count)| (Reg::new(index as u8).expect("GPR"), count))
            .filter(|(base, _)| {
                instructions
                    .iter()
                    .all(|instruction| Self::can_map(instruction, *base))
            })
            .max_by_key(|(_, count)| *count)
            .map(|(base, _)| base)
    }
    fn can_map(instruction: &Decoded, base: Reg) -> bool {
        if !instruction.touches.contains(base) {
            return true;
        }
        match instruction.action {
            Action::Memory(memory) => {
                memory.base == Base::Gpr(base)
                    && !memory.data_regs.contains(base)
                    && !matches!(memory.offset, isa::Offset::Register { reg, .. } if reg == base)
                    && !matches!(memory.writeback, Writeback::PostRegister(reg) if reg == base)
            }
            Action::Verbatim => {
                Self::address_update(instruction.word, base)
                    || Self::plain_move(instruction.word).is_some()
            }
            _ => false,
        }
    }
    fn address_update(word: u32, base: Reg) -> bool {
        if word & 31 != base.bits() {
            return false;
        }
        let rn = (word >> 5) & 31;
        let rm = (word >> 16) & 31;
        // Xd = Xd +/- shifted-or-extended Xm; never shift the mapped operand.
        let add_sub = rn == base.bits()
            && (word & 0xbf800000 == 0x91000000
                || (word & 0xbf000000 == 0x8b000000 && rm != base.bits()));
        // MADD/MSUB Xd,Xn,Xm,Xd: B belongs only to the accumulator.
        let multiply = word & 0xffe00000 == 0x9b000000
            && (word >> 10) & 31 == base.bits()
            && rn != base.bits()
            && rm != base.bits();
        add_sub || multiply
    }
    pub(super) fn plain_move(word: u32) -> Option<(Reg, Reg)> {
        // ORR Xd,XZR,Xm,LSL #0。W形、扩展、移位和零寄存器赋值不在此集合。
        (word & 0xffe0ffe0 == 0xaa0003e0 && word & 31 != 31 && (word >> 16) & 31 != 31).then(|| {
            (
                Reg::new((word & 31) as u8).expect("MOV Rd"),
                Reg::new(((word >> 16) & 31) as u8).expect("MOV Rm"),
            )
        })
    }
    pub(super) fn allocate_vectors(instructions: &[Decoded]) -> Result<Self, CompileError> {
        use yaxpeax_arm::armv8::a64::Operand;
        let mut used = [false; 32];
        for instruction in instructions {
            if let Some(raw) = &instruction.instruction {
                for operand in raw.operands {
                    let group = match operand {
                        Operand::SIMDRegister(_, n)
                        | Operand::SIMDRegisterElements(_, n, _)
                        | Operand::SIMDRegisterElementsLane(_, n, _, _)
                        | Operand::SIMDRegisterElementsMultipleLane(_, n, _, _, _) => Some((n, 1)),
                        Operand::SIMDRegisterGroup(_, n, _, count)
                        | Operand::SIMDRegisterGroupLane(n, _, count, _) => Some((n, count)),
                        _ => None,
                    };
                    if let Some((first, count)) = group {
                        for index in 0..count {
                            used[(first as usize + index as usize) & 31] = true;
                        }
                    }
                }
            }
        }
        let available: Vec<u8> = (0..32u8)
            .rev()
            .filter(|reg| !used[*reg as usize])
            .take(4)
            .collect();
        let vectors: [u8; 4] = available.try_into().map_err(|_| CompileError::Registers)?;
        Ok(Self {
            writes: instructions.iter().fold(RegSet::default(), |writes, instruction| {
                writes.union(instruction.writes)
            }),
            map: rename::identity(),
            pairs: Vec::new(),
            tls: None,
            vectors: Some(vectors),
            window: instructions.iter().any(|instruction|
                matches!(instruction.action, Action::Memory(memory) if memory.atomic == Atomic::LoadExclusive))
                .then_some(ValueLocation::VectorLane { vector: vectors[3], lane: 1 }),
            literal_base: None,
            mapped_base: None,
        })
    }
    pub(super) fn begin_instruction(
        &mut self,
        code: &mut Encoder,
        instruction: &Decoded,
    ) -> Result<(), CompileError> {
        let Some(vectors) = self.vectors else {
            return Ok(());
        };
        let local = Self::allocate_gpr(
            instruction.touches,
            core::slice::from_ref(instruction),
            false,
        )?;
        self.map = local.map;
        self.pairs = local.pairs;
        if self.pairs.len() > 4 {
            return Err(CompileError::Registers);
        }
        // 四对 CASP 别名需要占用全部 upper lane。先把 B 暂存于专用
        // x17,访存使用它,恢复受借 GPR 后再把 B 放回第四个 upper lane。
        if self.window.is_some() && self.pairs.len() == 4 {
            code.vector_to_gpr(Reg::X17, vectors[3], 1);
        }
        for (index, (guest, native)) in self.pairs.iter().enumerate() {
            code.vector_from_gpr(vectors[index], 1, *native);
            if let Some(role) = ENGINE_REGS.iter().position(|reg| reg == guest) {
                code.vector_to_gpr(*native, vectors[role], 0);
            } else {
                code.mov(*native, *guest);
            }
        }
        Ok(())
    }
    pub(super) fn finish_values(&self, code: &mut Encoder) {
        let Some(vectors) = self.vectors else {
            return;
        };
        for (guest, native) in &self.pairs {
            if let Some(role) = ENGINE_REGS.iter().position(|reg| reg == guest) {
                code.vector_from_gpr(vectors[role], 0, *native);
            } else {
                code.mov(*guest, *native);
            }
        }
        for (index, (_, native)) in self.pairs.iter().enumerate() {
            code.vector_to_gpr(*native, vectors[index], 1);
        }
    }
    pub(super) fn finish_instruction(&mut self, code: &mut Encoder) {
        if self.vectors.is_none() {
            return;
        }
        self.finish_values(code);
        if self.window.is_some() && self.pairs.len() == 4 {
            code.vector_from_gpr(self.vectors.unwrap()[3], 1, Reg::X17);
        }
        self.map = rename::identity();
        self.pairs.clear();
    }
    pub(super) fn vector_spills(&self) -> Vec<(u8, u32)> {
        self.vectors.map_or_else(Vec::new, |vectors| {
            vectors
                .iter()
                .enumerate()
                .map(|(index, reg)| (*reg, tlb::VECTOR_SPILLS + index as u32 * 16))
                .collect()
        })
    }
    pub(super) fn enter(&self, code: &mut Encoder) {
        if let Some(vectors) = self.vectors {
            for (index, vector) in vectors.iter().copied().enumerate() {
                code.store_vector(vector, ANCHOR, tlb::VECTOR_SPILLS + index as u32 * 16);
                let offset = if index < 3 {
                    tlb::home(ENGINE_REGS[index].index())
                } else {
                    crate::abi::TPIDR_OFFSET as u32
                };
                code.load64(Reg::X17, Base::Gpr(ANCHOR), offset);
                code.vector_from_gpr(vector, 0, Reg::X17);
            }
            if self.window.is_some() {
                code.load64(Reg::X17, Base::Gpr(ANCHOR), tlb::WINDOW_BASE);
                code.vector_from_gpr(vectors[3], 1, Reg::X17);
            }
            return;
        }
        for (guest, native) in &self.pairs {
            code.store64(*native, Base::Gpr(ANCHOR), tlb::spill(native.index()));
            if ENGINE_REGS.contains(guest) {
                code.load64(*native, Base::Gpr(ANCHOR), tlb::home(guest.index()));
            } else {
                code.mov(*native, *guest);
            }
        }
        if let Some(reg) = self.tls {
            code.store64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
            code.load64(reg, Base::Gpr(ANCHOR), crate::abi::TPIDR_OFFSET as u32);
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            code.store64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
            code.load64(reg, Base::Gpr(ANCHOR), tlb::WINDOW_BASE);
        }
        if let Some((reg, _)) = self.literal_base {
            code.store64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
        if let Some(base) = self.mapped_base {
            self.load_window(code, Reg::X17);
            let native = self.reg(base);
            code.add(native, native, Reg::X17);
        }
    }
    pub(super) fn leave(&self, code: &mut Encoder) {
        if let Some(vectors) = self.vectors {
            self.finish_values(code);
            for (index, vector) in vectors.iter().copied().enumerate() {
                code.vector_to_gpr(Reg::X17, vector, 0);
                let offset = if index < 3 {
                    tlb::home(ENGINE_REGS[index].index())
                } else {
                    crate::abi::TPIDR_OFFSET as u32
                };
                if index == 3 || self.writes.contains(ENGINE_REGS[index]) {
                    code.store64(Reg::X17, Base::Gpr(ANCHOR), offset);
                }
                code.load_vector(vector, ANCHOR, tlb::VECTOR_SPILLS + index as u32 * 16);
            }
            return;
        }
        self.restore_mapped(code);
        if let Some(reg) = self.tls {
            code.store64(reg, Base::Gpr(ANCHOR), crate::abi::TPIDR_OFFSET as u32);
            code.load64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
        for (guest, native) in &self.pairs {
            if ENGINE_REGS.contains(guest) {
                if self.writes.contains(*guest) {
                    code.store64(*native, Base::Gpr(ANCHOR), tlb::home(guest.index()));
                }
            } else {
                code.mov(*guest, *native);
            }
        }
        for (_, native) in &self.pairs {
            code.load64(*native, Base::Gpr(ANCHOR), tlb::spill(native.index()));
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            code.load64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
        if let Some((reg, _)) = self.literal_base {
            code.load64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
    }
    pub(super) fn locations(&self) -> [ValueLocation; 31] {
        let mut locations = core::array::from_fn(|n| {
            ValueLocation::Hardware(Reg::new(n as u8).expect("现场寄存器"))
        });
        for (index, guest) in ENGINE_REGS.iter().copied().enumerate() {
            locations[guest.index() as usize] =
                self.vectors
                    .map_or(ValueLocation::Image(tlb::home(guest.index())), |vectors| {
                        ValueLocation::VectorLane {
                            vector: vectors[index],
                            lane: 0,
                        }
                    });
        }
        for (index, (guest, native)) in self.pairs.iter().enumerate() {
            locations[guest.index() as usize] = ValueLocation::Hardware(*native);
            locations[native.index() as usize] = self.vectors.map_or(
                ValueLocation::Image(tlb::spill(native.index())),
                |vectors| ValueLocation::VectorLane {
                    vector: vectors[index],
                    lane: 1,
                },
            );
        }
        if let Some(reg) = self.tls {
            locations[reg.index() as usize] = ValueLocation::Image(tlb::spill(reg.index()));
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            locations[reg.index() as usize] = ValueLocation::Image(tlb::spill(reg.index()));
        }
        if let Some((reg, _)) = self.literal_base {
            locations[reg.index() as usize] = ValueLocation::Image(tlb::spill(reg.index()));
        }
        if let Some(base) = self.mapped_base {
            locations[base.index() as usize] = ValueLocation::Mapped(self.reg(base));
        }
        locations
    }

    pub(super) fn restore_mapped(&self, code: &mut Encoder) {
        if let Some(base) = self.mapped_base {
            self.load_window(code, Reg::X17);
            let native = self.reg(base);
            code.sub(native, native, Reg::X17);
        }
    }
    pub(super) fn tls_location(&self) -> ValueLocation {
        if let Some(vectors) = self.vectors {
            return ValueLocation::VectorLane {
                vector: vectors[3],
                lane: 0,
            };
        }
        self.tls.map_or(
            ValueLocation::Image(crate::abi::TPIDR_OFFSET as u32),
            ValueLocation::Hardware,
        )
    }
    pub(super) fn reg(&self, guest: Reg) -> Reg {
        self.map[guest.index() as usize]
    }
    pub(super) fn load_window(&self, code: &mut Encoder, destination: Reg) {
        match self.window {
            Some(ValueLocation::Hardware(reg)) => code.mov(destination, reg),
            Some(ValueLocation::VectorLane { vector, lane }) => {
                if self.pairs.len() == 4 {
                    if destination != Reg::X17 {
                        code.mov(destination, Reg::X17);
                    }
                } else {
                    code.vector_to_gpr(destination, vector, lane);
                }
            }
            None => code.load64(destination, Base::Gpr(ANCHOR), tlb::WINDOW_BASE),
            _ => unreachable!("window 只缓存于寄存器"),
        }
    }
}
