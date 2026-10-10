//! 块出口:直接出口与延迟直连补丁点、调用/返回配对、间接跳转查表。
#![forbid(unsafe_code)]

use super::*;

impl Compiler {
    pub(super) fn direct(&mut self, target: GuestPc) {
        self.aliases.leave(&mut self.code);
        self.exit_direct(target);
    }
    /// 已处于 canonical 现场的直接出口:不再归还寄存器别名。
    /// 出口首字是 NOP 补丁点:目标发布后改成直接 B(见 arena::lifecycle),
    /// 之前经可替换入口槽转移。
    pub(super) fn exit_direct(&mut self, target: GuestPc) {
        let contract = EntryContract::canonical(self.pin);
        let offset = self.code.offset() as u32;
        self.code.nop();
        self.literal(
            Reg::X17,
            RelocationKind::SlotLow {
                target,
                contract: contract.id,
            },
        );
        self.code.acquire64(Reg::X17, Reg::X17);
        let miss = self.code.label();
        self.code.zero(Reg::X17, true, false, miss);
        self.code.branch_register(Reg::X17);
        self.code.bind(miss);
        self.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
        self.requested(target, contract.id);
        self.runtime(RuntimeSymbol::Dispatch);
        self.exits.push(Exit {
            offset,
            target: ExitTarget::Direct(target),
            contract,
            polls: true,
            linkable: true,
        });
    }
    /// x16 = 分支目标表中 `key` 所在槽的地址。key 不能是 x16。
    pub(super) fn branch_slot(&mut self, key: Reg, page: u32) {
        use crate::abi::branch_cache::{HINT_BYTES, INDEX_BITS};
        self.code.extract(Reg::X16, key, 2, INDEX_BITS);
        self.code
            .add_shift(Reg::X16, ANCHOR, Reg::X16, HINT_BYTES.trailing_zeros());
        self.code.add_pages(Reg::X16, Reg::X16, page);
    }

    /// 调用点(guest BL/BLR,现场已是 canonical)。返回目标表记下
    /// (逻辑返回地址, 宿主落点),然后以宿主 BL 进入调用桩,硬件返回栈
    /// 因此压入落点;被调者的 RET 经同一张表回到落点,预测命中。落点
    /// 是继续执行逻辑返回地址的直接出口。调用桩把 guest LR 设为逻辑
    /// 返回地址后才转向被调目标,guest 看到的 LR 与原生执行一致。
    ///
    /// 返回时调用桩已绑定:x17 仍保存逻辑返回地址,x30 尚未写入。
    pub(super) fn enter_call(&mut self, next: GuestPc) {
        let pad = self.code.label();
        let stub = self.code.label();
        self.guest_constant(Reg::X17, next.0);
        self.branch_slot(Reg::X17, tlb::RETURN_PAGE);
        self.code.address(Reg::LR, pad);
        self.code.store_pair64(Reg::X17, Reg::LR, Reg::X16, 0);
        // x16 已被覆盖,后续出口不能携带地址钉。
        self.pin = None;
        self.code.call(stub);
        self.code.bind(pad);
        self.exit_direct(next);
        self.code.bind(stub);
    }

    pub(super) fn indirect(&mut self, reg: Reg, link: bool, next_pc: GuestPc, returning: bool) {
        // 无 link 的出口把目标留在 guest 寄存器(deferred);BLR 把目标写入
        // requested_pc,LR 改写后仍可取回。guest 不暴露 PAuth,带认证的
        // 分支在解码时已拒绝。
        let deferred = !link;
        if !deferred {
            self.code.mov(Reg::X17, self.aliases.reg(reg));
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        }
        self.aliases.leave(&mut self.code);
        if !deferred {
            self.code.small(Reg::X17, 0);
            self.code
                .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
        }
        let offset = self.code.offset() as u32;
        let slow = self.code.label();
        let page = if returning {
            tlb::RETURN_PAGE
        } else {
            tlb::TARGET_PAGE
        };
        if link {
            self.enter_call(next_pc);
            // 调用桩:guest LR 尚未写入,借 x30 保存目标完成查表。
            self.code
                .load64(Reg::LR, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.branch_slot(Reg::LR, page);
            self.code.load_pair64(Reg::X16, Reg::X17, Reg::X16, 0);
            self.code.xor(Reg::X16, Reg::X16, Reg::LR);
            let hit = self.code.label();
            self.code.zero(Reg::X16, true, false, hit);
            self.guest_constant(Reg::LR, next_pc.0);
            self.code.branch(slow);
            self.code.bind(hit);
            self.guest_constant(Reg::LR, next_pc.0);
            self.code.branch_register(Reg::X17);
        } else if !ENGINE_REGS.contains(&reg) {
            // 目标仍在 guest 寄存器:直接映射表一次比较。EOR/CBNZ 不改 NZCV。
            self.branch_slot(reg, page);
            self.code.load_pair64(Reg::X16, Reg::X17, Reg::X16, 0);
            self.code.xor(Reg::X16, Reg::X16, reg);
            self.code.zero(Reg::X16, true, true, slow);
            self.leave_to(Reg::X17, returning);
        } else {
            // guest x16/x17/x28 在保存槽:先比较 PC,命中后重新定位入口。
            self.indirect_target(reg, true);
            self.branch_slot(Reg::X17, page);
            self.code.load64(Reg::X16, Base::Gpr(Reg::X16), 0);
            self.code.xor(Reg::X16, Reg::X16, Reg::X17);
            self.code.zero(Reg::X16, true, true, slow);
            self.branch_slot(Reg::X17, page);
            self.code.load64(Reg::X17, Base::Gpr(Reg::X16), 8);
            self.leave_to(Reg::X17, returning);
        }
        self.code.bind(slow);
        let miss = self.code.label();
        self.literal(
            Reg::X16,
            RelocationKind::Const(Constant::Runtime(RuntimeSymbol::JumpRoot)),
        );
        self.indirect_target(reg, deferred);
        // A64 的取指对齐语义。未对齐目标走取指慢路径,不能向下取整
        // 后命中另一个合法指令的缓存入口。
        self.code.bit(Reg::X17, 0, true, miss);
        self.code.bit(Reg::X17, 1, true, miss);
        self.code
            .shift_right(Reg::X17, Reg::X17, u32::from(self.geometry.leaf_bits) + 2);
        self.code.add_shift(Reg::X16, Reg::X16, Reg::X17, 3);
        let root_read = self.code.offset();
        self.code.acquire64(Reg::X16, Reg::X16);
        self.fetch_site(root_read, next_pc, deferred.then_some(reg));
        self.code.zero(Reg::X16, true, false, miss);
        self.indirect_target(reg, deferred);
        self.code
            .extract(Reg::X17, Reg::X17, 2, u32::from(self.geometry.leaf_bits));
        self.code.add_shift(Reg::X16, Reg::X16, Reg::X17, 3);
        let leaf_read = self.code.offset();
        self.code.acquire64(Reg::X16, Reg::X16);
        self.fetch_site(leaf_read, next_pc, deferred.then_some(reg));
        self.code.zero(Reg::X16, true, false, miss);
        if returning {
            // 返回表只保存调用点落点;radix 给出的 canonical 入口不回填。
            self.code.mov(Reg::X17, Reg::X16);
        } else {
            self.fill_target(reg, deferred);
        }
        self.leave_to(Reg::X17, returning);
        self.code.bind(miss);
        if deferred {
            self.indirect_target(reg, true);
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.code.small(Reg::X17, 0);
            self.code
                .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
        }
        self.runtime(RuntimeSymbol::Dispatch);
        self.exits.push(Exit {
            offset,
            target: ExitTarget::Indirect(reg),
            contract: EntryContract::canonical(None),
            polls: true,
            linkable: false,
        });
    }

    /// guest 返回用 RET,硬件返回栈与调用点的 BL 保持同步;其余用 BR。
    pub(super) fn leave_to(&mut self, native: Reg, returning: bool) {
        if returning {
            self.code.return_register(native);
        } else {
            self.code.branch_register(native);
        }
    }

    /// radix 命中后(x16 = canonical 入口)把目标补入间接跳转表。
    /// 结束时 x17 = 入口;不改任何 guest 寄存器或 NZCV。
    pub(super) fn fill_target(&mut self, reg: Reg, deferred: bool) {
        self.code
            .store64(Reg::X16, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.indirect_target(reg, deferred);
        self.branch_slot(Reg::X17, tlb::TARGET_PAGE);
        self.code.store64(Reg::X17, Base::Gpr(Reg::X16), 0);
        self.code
            .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.code.store64(Reg::X17, Base::Gpr(Reg::X16), 8);
    }
    pub(super) fn indirect_target(&mut self, reg: Reg, deferred: bool) {
        if deferred {
            if ENGINE_REGS.contains(&reg) {
                self.code
                    .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::home(reg.index()));
            } else {
                self.code.mov(Reg::X17, reg);
            }
        } else {
            self.code
                .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        }
    }
    pub(super) fn fetch_site(&mut self, start: usize, source: GuestPc, target: Option<Reg>) {
        // 间接出口已回到 canonical 契约,包括 guest x16/x17/x28。
        let registers = core::array::from_fn(|index| {
            if [16, 17, 28].contains(&index) {
                ValueLocation::Image(tlb::home(index as u8))
            } else {
                ValueLocation::Hardware(Reg::new(index as u8).expect("现场寄存器"))
            }
        });
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: source,
            registers,
            sp: ValueLocation::MappedSp,
            tpidr: ValueLocation::Image(crate::abi::TPIDR_OFFSET as u32),
            write: false,
            instruction_fetch: true,
            fetch_target: target,
            vector_spills: Vec::new(),
        });
    }
    pub(super) fn branch(&mut self, instruction: &Decoded, branch: Branch) {
        let next = GuestPc(instruction.pc + 4);
        match branch {
            Branch::Direct { target, link } => {
                if link {
                    self.aliases.leave(&mut self.code);
                    self.enter_call(next);
                    self.code.mov(Reg::LR, Reg::X17);
                    self.exit_direct(GuestPc(target));
                } else {
                    self.direct(GuestPc(target));
                }
            }
            Branch::Condition { target, condition } => {
                let taken = self.code.label();
                self.code.condition(condition, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Compare {
                target,
                reg,
                nonzero,
                wide,
            } => {
                let taken = self.code.label();
                self.code.zero(self.aliases.reg(reg), wide, nonzero, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Test {
                target,
                reg,
                bit,
                nonzero,
            } => {
                let taken = self.code.label();
                self.code.bit(self.aliases.reg(reg), bit, nonzero, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Indirect {
                reg,
                link,
                returning,
            } => self.indirect(reg, link, next, returning),
        }
    }
}
