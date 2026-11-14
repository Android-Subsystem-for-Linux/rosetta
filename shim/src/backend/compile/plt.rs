//! A64 PLT 入口 `adrp x16, P; ldr x17, [x16, #o]; add x16, x16, #o; br x17` 一次发射：
//! x16 的中间值 P 只留在恢复布局里，GOT 项直接按常数地址读入 x17，两个保留寄存器
//! 各写回 Frame 一次，跳转从 x17 的原位查表。每条 guest 指令边界仍是精确恢复点。
use super::*;
use crate::recovery::{Binding, Location};

/// 识别出的 PLT 入口：x16 先取页地址 `page`，GOT 项在 `page + offset`。
#[derive(Clone, Copy)]
pub(in crate::backend) struct Plt {
    page: u64,
    offset: u64,
}

impl Compiler {
    /// position 起的四条指令是否构成 PLT 入口（地址连续、x16/x17 用法与链接器生成的
    /// 形式完全一致）。
    pub(in crate::backend) fn a64_plt(
        instructions: &[Instruction],
        position: usize,
    ) -> Option<Plt> {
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
                    address32: false,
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

    /// 发射 ADRP、LDR 与 ADD 三条；调用方随后照常发射 BR。指令开头的恢复点已建立。
    pub(in crate::backend) fn a64_plt_emit(
        &mut self,
        instructions: &[Instruction],
        plt: Plt,
    ) -> Result<(), CompileError> {
        let [_, load, add, branch] = instructions else {
            unreachable!("validated PLT entry");
        };
        let page = Binding {
            register: Register::Gpr(16),
            location: Location::GuestPc(plt.page),
        };
        let address = plt.page.wrapping_add(plt.offset);
        self.guest_constant(16, address);
        let adrp_done = self.layout(Layout {
            bindings: vec![page],
            ..Layout::default()
        });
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
        Ok(())
    }
}
