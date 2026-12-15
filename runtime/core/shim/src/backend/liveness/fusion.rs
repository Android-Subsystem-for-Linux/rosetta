//! x64 算术标志生产者与消费者的跨指令 NZCV 融合规划。
use super::{ALL, Flow, Index};
use crate::{backend::Compiler, ir::*};
use std::collections::BTreeSet;

/// 非相邻 x64 标志融合允许跨过的最大指令间隔（`consumer_pos - position`）。
const MAX_FUSE_GAP: usize = 8;

impl Compiler {
    /// 寄存器、立即数或一个内存操作数的 CMP/TEST，或写普通 GPR 的 ADD/SUB/AND/OR/XOR，
    /// 在直线路径上经至多 `MAX_FUSE_GAP` 条不改写 NZCV/x24 与恢复输入寄存器的指令到达只读
    /// NZCV 的消费者（块内 Jcc、寄存器源 32/64 位 CMOVcc 或寄存器目的 SETcc），且消费者
    /// 之后标志已死：只设置 NZCV，不写延迟记录。中间或消费者被打断时由 `recovery_base`
    /// 重建精确 RFLAGS。
    pub(super) fn x64_flags_fused(
        instructions: &[Instruction],
        flow: &Flow,
        live: &[u8],
        targets: &BTreeSet<u64>,
    ) -> Vec<Option<usize>> {
        (0..instructions.len())
            .map(|position| {
                let (producer_kind, preserved) =
                    Self::x64_fuse_producer_info(&instructions[position].operation)?;
                for step in 1..=MAX_FUSE_GAP {
                    let at = position + step;
                    let Some(candidate) = instructions.get(at) else {
                        break;
                    };
                    if candidate.pc != instructions[at - 1].next_pc()
                        || targets.contains(&candidate.pc)
                    {
                        break;
                    }
                    if Self::x64_fuse_consumer(candidate, producer_kind, &flow.index) {
                        return (flow.live_out(at, live, ALL) == 0).then_some(at);
                    }
                    if !Self::x64_fuse_preserves(&candidate.operation, preserved) {
                        break;
                    }
                }
                None
            })
            .collect()
    }

    fn x64_gpr_mask(register: Register) -> u16 {
        match register {
            Register::Gpr(index) | Register::HighByte(index) if index < 16 => 1 << index,
            _ => 0,
        }
    }

    fn x64_fuse_producer_info(operation: &Operation) -> Option<(Binary, u16)> {
        let Operation::Binary {
            kind,
            destination,
            left,
            right,
            ..
        } = *operation
        else {
            return None;
        };
        if Self::x64_nzcv_producer(operation) {
            let Some(BinaryDestination::Register(target)) = destination else {
                return None;
            };
            let right_mask = match right {
                Operand::Value(Value::Register(reg)) => Self::x64_gpr_mask(reg),
                _ => 0,
            };
            return Some((kind, Self::x64_gpr_mask(target) | right_mask));
        }
        if Self::x64_nzcv_compare(operation) {
            let mask = |operand| match operand {
                Operand::Value(Value::Register(reg)) => Self::x64_gpr_mask(reg),
                // 内存操作数由 x64_compare_nzcv 捕获到 x24，恢复不依赖内存或基址寄存器。
                _ => 0,
            };
            return Some((kind, mask(left) | mask(right)));
        }
        None
    }

    fn x64_fuse_consumer(instruction: &Instruction, producer_kind: Binary, index: &Index) -> bool {
        match instruction.operation {
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                condition: Some(Condition::X64(code)),
            } => {
                index.contains_key(&target)
                    && index.contains_key(&instruction.next_pc())
                    && !matches!(code & 15, 10 | 11)
            }
            Operation::X64Cmov {
                condition,
                destination: Register::Gpr(_),
                source: Operand::Value(Value::Register(Register::Gpr(_))),
                width: Width::Word | Width::Double,
            }
            | Operation::X64Set {
                condition,
                destination:
                    Operand::Value(Value::Register(Register::Gpr(0..=15) | Register::HighByte(0..=3))),
            } => Self::x64_nzcv_condition(producer_kind, condition).is_some(),
            _ => false,
        }
    }

    /// 融合生产者与消费者之间允许跨过的直线指令：绝不改写 NZCV/x24、不走软件 `#GP` 绕过
    /// `Artifact::recover`，且不覆写恢复精确 RFLAGS 所需的寄存器。
    fn x64_fuse_preserves(operation: &Operation, preserved: u16) -> bool {
        match *operation {
            Operation::Load { destination, .. }
            | Operation::Move { destination, .. }
            | Operation::Extend { destination, .. }
            | Operation::Address { destination, .. } => {
                Self::x64_gpr_mask(destination) & preserved == 0
            }
            Operation::Store { .. } | Operation::Nop | Operation::Pause => true,
            Operation::X64Push {
                source: Operand::Value(_),
                ..
            } => (1 << 4) & preserved == 0,
            Operation::X64Pop {
                destination: Operand::Value(Value::Register(destination)),
                ..
            } => ((1 << 4) | Self::x64_gpr_mask(destination)) & preserved == 0,
            _ => false,
        }
    }

    /// 32/64 位 ADD/SUB/AND/OR/XOR 写普通 GPR：结果直接写目的。右操作数不能是目的，
    /// 消费者被打断时才能由结果反推左操作数。
    pub(in crate::backend) fn x64_nzcv_producer(operation: &Operation) -> bool {
        match *operation {
            Operation::Binary {
                destination: Some(BinaryDestination::Register(Register::Gpr(target))),
                left: Operand::Value(Value::Register(Register::Gpr(left))),
                right: Operand::Value(right),
                width: Width::Word | Width::Double,
                flags: Flags::X64,
                ..
            } => {
                target < 16
                    && left == target
                    && match right {
                        Value::Register(Register::Gpr(right)) => right < 16 && right != target,
                        Value::Immediate(_) => true,
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// 寄存器、立即数或一个内存操作数的 CMP/TEST。内存只被读取，重做比较即重读。
    fn x64_nzcv_compare(operation: &Operation) -> bool {
        let Operation::Binary {
            kind: Binary::Sub | Binary::And,
            destination: None,
            left,
            right,
            flags: Flags::X64,
            ..
        } = operation
        else {
            return false;
        };
        let register = |operand: &Operand| {
            matches!(operand, Operand::Value(Value::Register(Register::Gpr(_))))
        };
        let source = |operand: &Operand| {
            register(operand) || matches!(operand, Operand::Value(Value::Immediate(_)))
        };
        match left {
            Operand::Memory(_) => source(right),
            _ => register(left) && (source(right) || matches!(right, Operand::Memory(_))),
        }
    }
}
