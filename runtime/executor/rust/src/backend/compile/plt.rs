//! A64 PLT 入口 `adrp x16, P; ldr x17, [x16, #o]; add x16, x16, #o; br x17` 一次发射：
//! x16 的中间值 P 只留在恢复布局里，GOT 项直接按常数地址读入 x17，两个保留寄存器
//! 各写回 Frame 一次，跳转从 x17 的原位查表。每条 guest 指令边界仍是精确恢复点。
use super::*;
use crate::recovery::{Binding, Location};

/// 识别出的 PLT 入口：x16 先取页地址 `page`，GOT 项在 `page + offset`。
#[derive(Clone, Copy)]
pub(crate) struct Plt {
    page: u64,
    offset: u64,
}

impl Plt {
    pub(crate) const fn address(self) -> u64 {
        self.page.wrapping_add(self.offset)
    }
}

impl Compiler {
    /// position 起的四条指令是否构成 PLT 入口（地址连续、x16/x17 用法与链接器生成的
    /// 形式完全一致）。
    pub(crate) fn a64_plt(instructions: &[Instruction], position: usize) -> Option<Plt> {
        let [adrp, load, add, branch] = instructions.get(position..position + 4)? else {
            return None;
        };
        let consecutive = [(adrp, load), (load, add), (add, branch)]
            .iter()
            .all(|(first, next)| first.next_pc() == next.pc);
        let x16 = Register::Gpr(16);
        let x17 = Register::Gpr(17);
        let Operation::Move {
            destination,
            source: Value::GuestPc(page),
            width: Width::Double,
        } = adrp.operation
        else {
            return None;
        };
        let Operation::Load {
            destination: loaded,
            address:
                MemoryAddress::Offset(Address {
                    base: Value::Register(base),
                    index: None,
                    displacement,
                    address_width: AddressWidth::Bits64,
                    segment: None,
                }),
            width: Width::Double,
            extension: LoadExtension::Zero,
            ordering: Ordering::Plain,
        } = load.operation
        else {
            return None;
        };
        let Operation::Binary {
            kind: Binary::Add,
            destination: Some(BinaryDestination::Register(sum)),
            left: Operand::Value(Value::Register(left)),
            right: Operand::Value(Value::Immediate(offset)),
            width: Width::Double,
            flags: Flags::Preserve,
        } = add.operation
        else {
            return None;
        };
        let jump = matches!(
            branch.operation,
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Register(target),
                condition: None,
            } if target == x17
        );
        (consecutive
            && jump
            && destination == x16
            && loaded == x17
            && base == x16
            && sum == x16
            && left == x16
            && u64::try_from(displacement) == Ok(offset))
        .then_some(Plt { page, offset })
    }

    /// 发射 A64 PLT：若 GOT 项已在编译期折叠，直接写回 `x17`/`x16` 并把 `BR x17` 降为
    /// 单指令分支 `ExitSlot`（返回 `true`，调用方跳过全部后续 3 条）；未折叠时发射前三条并
    /// 返回 `false`（由调用方照常发射 `BR x17`）。每条 guest 指令边界仍是精确恢复点。
    pub(in crate::backend) fn a64_plt_emit(
        &mut self,
        instructions: &[Instruction],
        plt: Plt,
    ) -> Result<bool, CompileError> {
        let [_, load, add, branch] = instructions else {
            unreachable!("validated PLT entry");
        };
        let page = Binding {
            register: Register::Gpr(16),
            location: Location::GuestPc(plt.page),
        };
        let address = plt.address();
        let adrp_done = self.layout(Layout {
            bindings: vec![page],
            ..Layout::default()
        });
        if let Some(target) = self.reads.u64_at(address) {
            self.rebase_safe = false;
            // 在 adrp.pc 恢复点内装入暂存 x17；写回前未改写任何 guest 寄存器。
            self.literal(17, target);
            // 在 load.pc 提交 x17=target（此前 x16 仍为 page，x17 仍为旧值）。
            self.checkpoint(Pc::Guest(load.pc), adrp_done, false);
            self.write(Register::Gpr(17), 17, Width::Double)?;
            // 在 add.pc 提交 x16=got_addr（此时 x17 已为 target，x16 仍为 page）。
            self.checkpoint(Pc::Guest(add.pc), adrp_done, false);
            self.literal(16, address);
            self.write(Register::Gpr(16), 16, Width::Double)?;
            self.checkpoint(Pc::Guest(branch.pc), 0, false);
            self.exit(ExitKind::Jump, Value::Immediate(target), 4)?;
            return Ok(true);
        }
        self.guest_constant(16, address);
        // LDR X17, [X27, X16]：GOT 读取故障时停在 LDR，x16 是 ADRP 的结果。
        self.checkpoint(Pc::Guest(load.pc), adrp_done, true);
        self.code.push_u32(0xf870_6b71);
        let loaded = self.layout(Layout {
            bindings: vec![
                page,
                Binding {
                    register: Register::Gpr(17),
                    location: Location::Hardware(17),
                },
            ],
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(add.pc), loaded, false);
        self.write(Register::Gpr(17), 17, Width::Double)?;
        self.checkpoint(Pc::Guest(add.pc), adrp_done, false);
        self.write(Register::Gpr(16), 16, Width::Double)?;
        self.checkpoint(Pc::Guest(branch.pc), 0, false);
        Ok(false)
    }
}
