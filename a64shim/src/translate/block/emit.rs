//! 单条指令、自循环与区域内分支的发射,以及字面量池、轮询与故障现场。
#![forbid(unsafe_code)]

use super::*;

impl Compiler {
    pub(super) fn loop_end_pin(
        &self,
        instructions: &[Decoded],
        pin: Option<Base>,
    ) -> Result<(Option<Base>, usize), CompileError> {
        // 用真正的发射规则求循环出口状态;不另维护一份 clobber/写回规则。
        let mut trial = Self {
            code: Encoder::new(),
            literals: Vec::new(),
            relocations: Vec::new(),
            recipes: Vec::new(),
            exits: Vec::new(),
            entry: self.entry,
            pin,
            aliases: self.aliases.clone(),
            pc: self.pc,
            geometry: self.geometry,
            region_end: self.region_end,
            internal: BTreeMap::new(),
            back_targets: BTreeSet::new(),
            cold: Vec::new(),
        };
        for instruction in &instructions[..instructions.len() - 1] {
            trial
                .aliases
                .begin_instruction(&mut trial.code, instruction)?;
            trial.instruction(instruction)?;
            trial.aliases.finish_instruction(&mut trial.code);
        }
        Ok((trial.pin, trial.code.offset()))
    }
    /// 两次逻辑迭代共用一次区域寄存器准备。每次条件判断仍发生在
    /// 原 PC,任意一次可正常退出;每两次迭代轮询一次,不省略中断。
    pub(super) fn self_loop(&mut self, instructions: &[Decoded]) -> Result<(), CompileError> {
        let last = instructions.last().ok_or(CompileError::Input)?;
        let seed = if self.aliases.vectors.is_none() && instructions.iter().any(|instruction|
            matches!(instruction.action, Action::Memory(memory) if matches!(memory.base, Base::Gpr(_)))) {
            let (candidate, ordinary_bytes) = self.loop_end_pin(instructions, None)?;
            if let Some(base) = candidate {
                let (end, seeded_bytes) = self.loop_end_pin(instructions, Some(base))?;
                (end == Some(base) && seeded_bytes < ordinary_bytes).then_some(base)
            } else { None }
        } else { None };
        if let Some(base) = seed {
            self.pin(base);
        } else {
            self.pin = None;
        }
        let head = self.code.label();
        self.code.bind(head);
        self.region_poll(self.pc);
        for iteration in 0..2 {
            for instruction in &instructions[..instructions.len() - 1] {
                self.aliases
                    .begin_instruction(&mut self.code, instruction)?;
                self.instruction(instruction)?;
                self.aliases.finish_instruction(&mut self.code);
            }
            self.aliases.begin_instruction(&mut self.code, last)?;
            let mut branch = match last.action {
                Action::Branch(branch) => branch,
                _ => return Err(CompileError::Input),
            };
            if self.aliases.vectors.is_some() {
                if let Branch::Compare { reg, .. } | Branch::Test { reg, .. } = &mut branch {
                    self.code.mov(Reg::X17, self.aliases.reg(*reg));
                    *reg = Reg::X17;
                }
                self.aliases.finish_instruction(&mut self.code);
            }
            let taken = if iteration == 0 {
                self.code.label()
            } else {
                head
            };
            let unconditional = matches!(
                branch,
                Branch::Direct { link: false, .. }
                    | Branch::Condition {
                        condition: 14..=15,
                        ..
                    }
            );
            match branch {
                Branch::Direct { link: false, .. }
                | Branch::Condition {
                    condition: 14..=15, ..
                } => self.code.branch(taken),
                Branch::Condition { condition, .. } => self.code.condition(condition, taken),
                Branch::Compare {
                    reg, wide, nonzero, ..
                } => self.code.zero(self.aliases.reg(reg), wide, nonzero, taken),
                Branch::Test {
                    reg, bit, nonzero, ..
                } => self.code.bit(self.aliases.reg(reg), bit, nonzero, taken),
                _ => return Err(CompileError::Input),
            }
            if !unconditional {
                self.direct(GuestPc(last.pc + 4));
            }
            if iteration == 0 {
                self.code.bind(taken);
            }
            // 第一轮的退出代码只在 false 路径执行。true 路径继续
            // 使用同一份别名分配;其静态 pin 仍由第一轮体决定。
        }
        debug_assert!(
            seed.is_none() || self.pin == seed,
            "循环出口地址钉与入口不一致"
        );
        Ok(())
    }
    pub(super) fn region_branch(&mut self, instruction: &Decoded) -> Result<(), CompileError> {
        // 成功的 fallthrough 路径不离开别名分配,因此没有辅助 store。
        // taken 出口才归还别名和钉契约;其后由正常派发处理。
        let target = match instruction.action {
            Action::Branch(
                Branch::Direct {
                    target,
                    link: false,
                }
                | Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => target,
            _ => return Err(CompileError::Input),
        };
        if let Some(label) = self.internal.get(&target).copied() {
            match instruction.action {
                Action::Branch(Branch::Direct { link: false, .. }) => self.code.branch(label),
                Action::Branch(Branch::Condition { condition, .. }) => {
                    self.code.condition(condition, label)
                }
                Action::Branch(Branch::Compare {
                    reg, nonzero, wide, ..
                }) => self.code.zero(self.aliases.reg(reg), wide, nonzero, label),
                Action::Branch(Branch::Test {
                    reg, bit, nonzero, ..
                }) => self.code.bit(self.aliases.reg(reg), bit, nonzero, label),
                _ => return Err(CompileError::Input),
            };
            return Ok(());
        }
        if matches!(
            instruction.action,
            Action::Branch(Branch::Direct { link: false, .. })
        ) {
            self.direct(GuestPc(target));
            return Ok(());
        }
        if matches!(
            instruction.action,
            Action::Branch(Branch::Condition {
                condition: 14..=15,
                ..
            })
        ) {
            self.direct(GuestPc(target));
            return Ok(());
        }
        let continuation = self.code.label();
        let target = match instruction.action {
            Action::Branch(Branch::Condition { target, condition }) => {
                self.code.condition(condition ^ 1, continuation);
                target
            }
            Action::Branch(Branch::Compare {
                target,
                reg,
                nonzero,
                wide,
            }) => {
                self.code
                    .zero(self.aliases.reg(reg), wide, !nonzero, continuation);
                target
            }
            Action::Branch(Branch::Test {
                target,
                reg,
                bit,
                nonzero,
            }) => {
                self.code
                    .bit(self.aliases.reg(reg), bit, !nonzero, continuation);
                target
            }
            _ => return Err(CompileError::Input),
        };
        self.direct(GuestPc(target));
        self.code.bind(continuation);
        Ok(())
    }
    pub(super) fn region_poll(&mut self, pc: GuestPc) {
        let label = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, true, label);
        // 只在实际暂停/中断时归还别名。正常独占序列不产生辅助 store。
        self.cold.push(Cold::RegionSafepoint {
            label,
            pc,
            aliases: self.aliases.clone(),
        });
    }
    pub(super) fn literal(&mut self, reg: Reg, kind: RelocationKind) {
        let label = self.code.label();
        self.code.literal(reg, label);
        self.literals.push((label, kind));
    }
    pub(super) fn guest_constant(&mut self, reg: Reg, value: u64) {
        self.literal(
            reg,
            RelocationKind::Const(Constant::GuestRelative(value.wrapping_sub(self.pc.0) as i64)),
        );
    }
    pub(super) fn runtime(&mut self, symbol: RuntimeSymbol) {
        self.literal(Reg::X16, RelocationKind::Const(Constant::Runtime(symbol)));
        self.code.branch_register(Reg::X16);
    }
    pub(super) fn requested(&mut self, pc: GuestPc, contract: ContractId) {
        self.guest_constant(Reg::X17, pc.0);
        self.code
            .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        self.code.small(Reg::X17, contract.0);
        self.code
            .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
    }
    /// 入口轮询。热路径只有一次读取和一条不跳转的 CBNZ,安全点出口放在
    /// 发射物末尾(见 [`Self::cold_paths`])。
    pub(super) fn poll(&mut self, pc: GuestPc) {
        let label = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, true, label);
        self.cold.push(Cold::Safepoint {
            label,
            pc,
            contract: self.entry.id,
        });
    }
    /// 正常执行不经过的代码集中在块尾,热路径的条件分支因此都不跳转。
    pub(super) fn cold_paths(&mut self) {
        for path in core::mem::take(&mut self.cold) {
            match path {
                Cold::Safepoint {
                    label,
                    pc,
                    contract,
                } => {
                    self.code.bind(label);
                    self.requested(pc, contract);
                    self.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
                    self.runtime(RuntimeSymbol::Safepoint);
                }
                Cold::RegionSafepoint { label, pc, aliases } => {
                    self.code.bind(label);
                    aliases.leave(&mut self.code);
                    self.requested(pc, ContractId(0));
                    self.runtime(RuntimeSymbol::Safepoint);
                }
            }
        }
    }
    pub(super) fn memory_site(&mut self, instruction: &Decoded, start: usize, write: bool) {
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: GuestPc(instruction.pc),
            registers: self.aliases.locations(),
            sp: ValueLocation::MappedSp,
            tpidr: self.aliases.tls_location(),
            write,
            instruction_fetch: false,
            fetch_target: None,
            vector_spills: self.aliases.vector_spills(),
        });
    }
    pub(super) fn base(&self, base: Base) -> Base {
        match base {
            Base::Gpr(reg) => Base::Gpr(self.aliases.reg(reg)),
            Base::Sp => Base::Sp,
        }
    }
    pub(super) fn pin(&mut self, base: Base) {
        if self.pin == Some(base) {
            return;
        }
        self.aliases.load_window(&mut self.code, Reg::X17);
        match self.base(base) {
            Base::Gpr(reg) => self.code.add(Reg::X16, reg, Reg::X17),
            Base::Sp => {
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.code.add(Reg::X16, Reg::X16, Reg::X17);
            }
        }
        self.pin = Some(base);
    }
    pub(super) fn instruction(&mut self, instruction: &Decoded) -> Result<(), CompileError> {
        match instruction.action {
            Action::Memory(memory) => {
                let indexed = instruction.is_pointer_chase()
                    && matches!(self.aliases.window, Some(ValueLocation::Hardware(_)));
                let start = if indexed {
                    let Some(ValueLocation::Hardware(window)) = self.aliases.window else {
                        unreachable!()
                    };
                    let Base::Gpr(base) = memory.base else {
                        unreachable!()
                    };
                    let start = self.code.offset();
                    let base = self.aliases.reg(base);
                    self.code.load64_indexed(base, window, base);
                    start
                } else {
                    if memory.base != Base::Sp {
                        self.pin(memory.base);
                    }
                    // 原指令保留 native 基址的写回，SP 保留硬件对齐语义。
                    let word = rename::rename(instruction.word, &self.aliases.map)?;
                    let word = if memory.base == Base::Sp {
                        word
                    } else {
                        (word & !(31 << 5)) | (Reg::X16.bits() << 5)
                    };
                    let start = self.code.offset();
                    self.code.raw(word);
                    start
                };
                self.memory_site(instruction, start, memory.write);
                if memory.writeback != Writeback::None
                    && let Base::Gpr(base) = memory.base
                {
                    // 硬件在异常入口留下什么写回值,就还原什么值;
                    // 不假定所有 CPU 的中止都发生在写回之前。
                    self.recipes.last_mut().expect("访存现场").registers[base.index() as usize] =
                        ValueLocation::Mapped(Reg::X16);
                }
                match if memory.base == Base::Sp {
                    Writeback::None
                } else {
                    memory.writeback
                } {
                    Writeback::None => {}
                    Writeback::Pre(delta) | Writeback::Post(delta) => {
                        self.adjust(self.base(memory.base), delta)
                    }
                    Writeback::PostRegister(reg) => {
                        let rn = self.base(memory.base);
                        match rn {
                            Base::Gpr(base) => self.code.add(base, base, self.aliases.reg(reg)),
                            Base::Sp => {
                                self.code.add_immediate(Base::Gpr(Reg::X17), Base::Sp, 0);
                                self.code.add(Reg::X17, Reg::X17, self.aliases.reg(reg));
                                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X17), 0);
                            }
                        }
                    }
                }
                if memory.base == Base::Sp
                    && memory.writeback != Writeback::None
                    && self.pin == Some(Base::Sp)
                {
                    self.pin = None;
                }
                // SP 寻址不会重新建立 x16。它写入继承钉的逻辑寄存器时,
                // 旧 native 地址必须撤销;不能只检查当前访存的 Rn。
                if self.pin.is_some_and(|base| matches!(base, Base::Gpr(reg)
                    if memory.data_regs.contains(reg) && (!memory.write
                        || matches!(memory.atomic, Atomic::ReadModifyWrite | Atomic::StoreExclusive)))) {
                    self.pin = None;
                }
            }
            Action::Literal {
                address,
                rt,
                bytes,
                vector,
                signed,
            } => {
                self.literal(
                    Reg::X16,
                    RelocationKind::MapAddress(address.wrapping_sub(self.pc.0) as i64),
                );
                let opcode = if vector {
                    match bytes {
                        4 => 0xbd400000,
                        8 => 0xfd400000,
                        16 => 0x3dc00000,
                        _ => return Err(CompileError::Input),
                    }
                } else if signed {
                    0xb9800000
                } else if bytes == 8 {
                    0xf9400000
                } else {
                    0xb9400000
                };
                let target = if vector { rt } else { self.aliases.reg(rt) };
                let start = self.code.offset();
                self.code
                    .raw(opcode | (Reg::X16.bits() << 5) | target.bits());
                self.memory_site(instruction, start, false);
                self.pin = None;
            }
            Action::PcRelative { value, rd } => {
                self.guest_constant(self.aliases.reg(rd), value);
                self.clobber(instruction);
            }
            Action::TpidrRead(reg) => {
                if let Some(vectors) = self.aliases.vectors {
                    self.code
                        .vector_to_gpr(self.aliases.reg(reg), vectors[3], 0);
                } else if let Some(tls) = self.aliases.tls {
                    self.code.mov(self.aliases.reg(reg), tls);
                } else {
                    self.code.load64(
                        self.aliases.reg(reg),
                        Base::Gpr(ANCHOR),
                        crate::abi::TPIDR_OFFSET as u32,
                    );
                }
                self.clobber(instruction);
            }
            Action::TpidrReadOnly(reg) => {
                self.code.mov(self.aliases.reg(reg), Reg::ZERO);
                self.clobber(instruction);
            }
            Action::TpidrWrite(reg) => {
                if let Some(vectors) = self.aliases.vectors {
                    self.code
                        .vector_from_gpr(vectors[3], 0, self.aliases.reg(reg));
                } else if let Some(tls) = self.aliases.tls {
                    self.code.mov(tls, self.aliases.reg(reg));
                } else {
                    self.code.store64(
                        self.aliases.reg(reg),
                        Base::Gpr(ANCHOR),
                        crate::abi::TPIDR_OFFSET as u32,
                    );
                }
            }
            Action::InvertCarry => {
                let start = self.code.offset();
                self.code.raw(instruction.word);
                self.memory_site(instruction, start, false);
            }
            Action::StackArithmetic => {
                // 最常见的 64 位 SP→SP 加减只改变 G 的位移,原生执行
                // 已保持 B+G;不能把这项优化应用到会产生 NZCV 的指令。
                let immediate = instruction.word & 0x1f000000 == 0x11000000;
                let extended = instruction.word & 0x1f200000 == 0x0b200000;
                if instruction.word >> 31 != 0
                    && instruction.word & (1 << 29) == 0
                    && (immediate || extended)
                    && instruction.word & 31 == 31
                    && (instruction.word >> 5) & 31 == 31
                {
                    let start = self.code.offset();
                    self.code
                        .raw(rename::rename(instruction.word, &self.aliases.map)?);
                    self.memory_site(instruction, start, false);
                    self.pin = None;
                    return Ok(());
                }
                // mov Xd,SP(ADD #0)直接得到 G,不用临时改写硬件 SP。
                if instruction.word & 0xffffffe0 == 0x910003e0 && instruction.word & 31 != 31 {
                    self.aliases.load_window(&mut self.code, Reg::X17);
                    self.code.sub_sp(
                        self.aliases
                            .reg(Reg::new((instruction.word & 31) as u8).expect("目的寄存器")),
                        Reg::X17,
                    );
                    self.clobber(instruction);
                    return Ok(());
                }
                // 仅在 guest 显式读取/运算 SP 时暂时还原 G。访存不经过
                // 这段,从而 SP 密集代码仍使用原生寻址和对齐检查。
                self.aliases.load_window(&mut self.code, Reg::X17);
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.code.sub(Reg::X16, Reg::X16, Reg::X17);
                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X16), 0);
                let word = rename::rename(instruction.word, &self.aliases.map)?;
                let start = self.code.offset();
                self.code.raw(word);
                self.memory_site(instruction, start, false);
                self.recipes.last_mut().expect("刚生成的现场").sp = ValueLocation::HardwareSp;
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.aliases.load_window(&mut self.code, Reg::X17);
                self.code.add(Reg::X16, Reg::X16, Reg::X17);
                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X16), 0);
                self.pin = None;
            }
            Action::Verbatim => {
                let word = rename::rename(instruction.word, &self.aliases.map)?;
                let start = self.code.offset();
                self.code.raw(word);
                self.memory_site(instruction, start, false);
                if !self.mirror_immediate(instruction) {
                    self.clobber(instruction);
                }
            }
            Action::Hint => {}
            Action::Syscall => self.boundary(
                GuestPc(instruction.pc + 4),
                RuntimeSymbol::Syscall,
                ExitTarget::Syscall(GuestPc(instruction.pc + 4)),
            ),
            Action::InstructionSync => {
                let start = self.code.offset();
                self.code.raw(instruction.word);
                self.memory_site(instruction, start, false);
                // 下一条指令及其同页直连目标须重新选择本地入口。
                self.boundary(
                    GuestPc(instruction.pc + 4),
                    RuntimeSymbol::InstructionSync,
                    ExitTarget::Direct(GuestPc(instruction.pc + 4)),
                );
            }
            Action::Reject(_) => self.boundary(
                GuestPc(instruction.pc),
                RuntimeSymbol::FaultReenter,
                ExitTarget::Fault(GuestPc(instruction.pc)),
            ),
            Action::Branch(branch) => self.branch(instruction, branch),
            Action::Cache { reg, operation } => match operation {
                CacheOp::Clean | CacheOp::Zero => {
                    self.aliases.load_window(&mut self.code, Reg::X16);
                    self.code.add(Reg::X16, self.aliases.reg(reg), Reg::X16);
                    let start = self.code.offset();
                    self.code.raw((instruction.word & !31) | Reg::X16.bits());
                    self.memory_site(instruction, start, operation == CacheOp::Zero);
                    self.pin = None;
                }
                CacheOp::Invalidate => {
                    self.code.mov(Reg::X17, self.aliases.reg(reg));
                    self.code.store64(Reg::X17, Base::Gpr(ANCHOR), tlb::PIN);
                    // 原生 IC 保留地址翻译/权限异常,然后另行撤销 DBT
                    // 缓存;仅通知失效会把无映射地址的异常吞掉。
                    self.aliases.load_window(&mut self.code, Reg::X16);
                    self.code.add(Reg::X16, self.aliases.reg(reg), Reg::X16);
                    let start = self.code.offset();
                    self.code.raw((instruction.word & !31) | Reg::X16.bits());
                    self.memory_site(instruction, start, false);
                    self.pin = None;
                    self.boundary(
                        GuestPc(instruction.pc + 4),
                        RuntimeSymbol::CacheInvalidate,
                        ExitTarget::Direct(GuestPc(instruction.pc + 4)),
                    );
                }
            },
        }
        Ok(())
    }
    pub(super) fn adjust(&mut self, base: Base, delta: i64) {
        if delta >= 0 {
            self.code.add_immediate(base, base, delta as u32);
        } else {
            self.code.sub_immediate(base, base, (-delta) as u32);
        }
    }
    pub(super) fn clobber(&mut self, instruction: &Decoded) {
        if self.pin.is_some_and(|base| match base {
            Base::Gpr(reg) => instruction.writes.contains(reg),
            Base::Sp => instruction.writes_sp,
        }) {
            self.pin = None;
        }
    }
    pub(super) fn mirror_immediate(&mut self, instruction: &Decoded) -> bool {
        let Some(Base::Gpr(base)) = self.pin else {
            return false;
        };
        let word = instruction.word;
        // 仅接受 64 位 ADD/SUB immediate 且 Rd==Rn==钉住基址。
        // 保留 sh/imm12/加减方向,镜像本身清 S,不会覆盖 guest NZCV。
        // W 形、不同目的寄存器和其他算术仍按保守规则撤销钉。
        if word >> 31 == 0
            || word & 0x1f800000 != 0x11000000
            || word & 31 != base.bits()
            || (word >> 5) & 31 != base.bits()
        {
            return false;
        }
        self.code
            .raw((word & !((1 << 29) | (31 << 5) | 31)) | (Reg::X16.bits() << 5) | Reg::X16.bits());
        true
    }
    pub(super) fn boundary(&mut self, pc: GuestPc, symbol: RuntimeSymbol, target: ExitTarget) {
        self.aliases.leave(&mut self.code);
        self.requested(pc, ContractId(0));
        let offset = self.code.offset() as u32;
        self.runtime(symbol);
        self.exits.push(Exit {
            offset,
            target,
            contract: EntryContract::canonical(None),
            polls: true,
            linkable: false,
        });
    }
    pub(super) fn pool(&mut self) {
        self.code.align(8);
        for (label, kind) in self.literals.drain(..) {
            self.code.bind(label);
            let offset = self.code.offset() as u32;
            self.code.data(0);
            self.relocations.push(Relocation { offset, kind });
        }
    }
}
