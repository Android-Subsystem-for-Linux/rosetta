//! x64 算术标志生产者与消费者的跨指令 NZCV 融合规划。
use super::{ALL, Flow, Index};
use crate::{backend::Compiler, ir::*, source::Isa};
use std::collections::BTreeSet;

/// 非相邻 x64 标志融合允许跨过的最大指令间隔（`consumer_pos - position`）。
const MAX_FUSE_GAP: usize = 8;

#[derive(Clone, Copy)]
enum FuseProducer {
    Binary(Binary),
    IncDec(Binary),
    FpCompare,
}

impl Compiler {
    /// 寄存器、立即数或一个内存操作数的 CMP/TEST，写普通 GPR 的 ADD/SUB/AND/OR/XOR 或
    /// 32/64 位 INC/DEC，以及 `fast_nan` 下的 UCOMIS/COMIS，在直线路径上经至多
    /// `MAX_FUSE_GAP` 条不破坏 NZCV/x24 与恢复输入寄存器的指令到达一个或多个只读 NZCV 的
    /// 消费者（块内 Jcc、寄存器源 32/64 位 CMOVcc 或寄存器目的 SETcc），且末消费者之后
    /// 标志全死、中间条件分支的转移目标同样标志全死：只设置 NZCV，不写延迟记录。
    pub(super) fn x64_flags_fused(
        isa: Isa,
        instructions: &[Instruction],
        flow: &Flow,
        live: &[u8],
        targets: &BTreeSet<u64>,
        fast_forwards: &[(usize, u64)],
        fast_nan: bool,
    ) -> Vec<Option<usize>> {
        (0..instructions.len())
            .map(|position| {
                let (producer, preserved) =
                    Self::x64_fuse_producer_info(&instructions[position].operation, fast_nan)?;
                for step in 1..=MAX_FUSE_GAP {
                    let at = position + step;
                    let Some(candidate) = instructions.get(at) else {
                        break;
                    };
                    if candidate.pc != instructions[at - 1].next_pc_for(isa)
                        || targets.contains(&candidate.pc)
                        || fast_forwards
                            .binary_search_by_key(&at, |&(pos, _)| pos)
                            .is_ok()
                    {
                        break;
                    }
                    if Self::x64_fuse_consumer(isa, candidate, producer, &flow.index) {
                        if flow.live_out(at, live, ALL) == 0 {
                            return Some(at);
                        }
                        if Self::x64_fuse_intermediate_consumer(
                            candidate, producer, preserved, flow, live,
                        ) {
                            continue;
                        }
                        break;
                    }
                    if !Self::x64_fuse_preserves(&candidate.operation, producer, preserved) {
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

    fn x64_fuse_producer_info(
        operation: &Operation,
        fast_nan: bool,
    ) -> Option<(FuseProducer, u16)> {
        if let Operation::Binary {
            kind,
            destination,
            left,
            right,
            ..
        } = *operation
        {
            if Self::x64_nzcv_producer(operation) {
                let Some(BinaryDestination::Register(target)) = destination else {
                    return None;
                };
                let right_mask = match right {
                    Operand::Value(Value::Register(reg)) => Self::x64_gpr_mask(reg),
                    _ => 0,
                };
                return Some((
                    FuseProducer::Binary(kind),
                    Self::x64_gpr_mask(target) | right_mask,
                ));
            }
            if Self::x64_nzcv_compare(operation) {
                let mask = |operand| match operand {
                    Operand::Value(Value::Register(reg)) => Self::x64_gpr_mask(reg),
                    // 内存操作数由 x64_compare_nzcv 捕获到 x24，恢复不依赖内存或基址寄存器。
                    _ => 0,
                };
                return Some((FuseProducer::Binary(kind), mask(left) | mask(right)));
            }
            return None;
        }
        if Self::x64_nzcv_unary(operation) {
            let Operation::X64Unary {
                kind,
                destination: Operand::Value(Value::Register(target)),
                ..
            } = *operation
            else {
                unreachable!("validated INC/DEC producer");
            };
            let binary = if kind == UnaryKind::Inc {
                Binary::Add
            } else {
                Binary::Sub
            };
            return Some((FuseProducer::IncDec(binary), Self::x64_gpr_mask(target)));
        }
        if fast_nan && Self::x64_nzcv_fp_compare(operation) {
            return Some((FuseProducer::FpCompare, 0));
        }
        None
    }

    fn x64_fuse_consumer(
        isa: Isa,
        instruction: &Instruction,
        producer: FuseProducer,
        index: &Index,
    ) -> bool {
        match instruction.operation {
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                condition: Some(Condition::X64(code)),
            } => {
                if !index.contains_key(&target)
                    || !index.contains_key(&instruction.next_pc_for(isa))
                {
                    return false;
                }
                match producer {
                    FuseProducer::Binary(_) => !matches!(code & 15, 10 | 11),
                    FuseProducer::IncDec(_) => !matches!(code & 15, 2 | 3 | 6 | 7 | 10 | 11),
                    FuseProducer::FpCompare => {
                        matches!(code & 15, 2 | 3 | 4 | 5 | 6 | 7 | 10 | 11)
                    }
                }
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
            } => match producer {
                FuseProducer::Binary(kind) => Self::x64_nzcv_condition(kind, condition).is_some(),
                FuseProducer::IncDec(kind) => {
                    !matches!(condition & 15, 2 | 3 | 6 | 7 | 10 | 11)
                        && Self::x64_nzcv_condition(kind, condition).is_some()
                }
                FuseProducer::FpCompare => Self::x64_fp_compare_condition(condition).is_some(),
            },
            _ => false,
        }
    }

    fn x64_fuse_intermediate_consumer(
        instruction: &Instruction,
        producer: FuseProducer,
        preserved: u16,
        flow: &Flow,
        live: &[u8],
    ) -> bool {
        match instruction.operation {
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                condition: Some(Condition::X64(_)),
            } => flow.index.get(&target).is_some_and(|&pos| live[pos] == 0),
            Operation::X64Cmov { destination, .. }
                if !matches!(producer, FuseProducer::FpCompare) =>
            {
                Self::x64_gpr_mask(destination) & preserved == 0
            }
            Operation::X64Set {
                destination: Operand::Value(Value::Register(destination)),
                ..
            } if !matches!(producer, FuseProducer::FpCompare) => {
                Self::x64_gpr_mask(destination) & preserved == 0
            }
            _ => false,
        }
    }

    /// 融合生产者与消费者之间允许跨过的直线指令：绝不改写 NZCV/x24、不走软件 `#GP` 绕过
    /// `Artifact::recover`，且不覆写恢复精确 RFLAGS 所需的寄存器。
    fn x64_fuse_preserves(operation: &Operation, producer: FuseProducer, preserved: u16) -> bool {
        if matches!(producer, FuseProducer::FpCompare) {
            // UCOMIS 融合以重放原指令恢复，中间只允许无架构副作用的指令。
            return matches!(operation, Operation::Nop | Operation::Pause);
        }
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

    /// 32/64 位寄存器 INC/DEC：可用单条 ADDS/SUBS #1 同时更新目的与 NZCV。
    pub(in crate::backend) fn x64_nzcv_unary(operation: &Operation) -> bool {
        matches!(
            *operation,
            Operation::X64Unary {
                kind: UnaryKind::Inc | UnaryKind::Dec,
                destination: Operand::Value(Value::Register(Register::Gpr(0..=15))),
                width: Width::Word | Width::Double,
            }
        )
    }

    /// 标量 UCOMIS/COMIS（含 128 位 VEX 形式）：FASTNAN 下可用单条 FCMP 喂给消费者。
    pub(in crate::backend) fn x64_nzcv_fp_compare(operation: &Operation) -> bool {
        matches!(
            *operation,
            Operation::Vector(VectorOp::Compare { .. })
                | Operation::Vex {
                    operation: VectorOp::Compare { .. },
                    wide: false,
                }
        )
    }

    /// `TEST r, r; ...; JE/JNE`（唯一消费者，32/64 位 GPR）：省略 TST，直接发射单条 CBZ/CBNZ。
    pub(in crate::backend) fn x64_zero_branch_fusion(
        instructions: &[Instruction],
        position: usize,
        consumer_pos: usize,
    ) -> Option<(u8, bool, bool)> {
        let Operation::Binary {
            kind: Binary::And,
            destination: None,
            left: Operand::Value(Value::Register(Register::Gpr(reg))),
            right: Operand::Value(Value::Register(Register::Gpr(right))),
            width: width @ (Width::Word | Width::Double),
            flags: Flags::X64,
        } = instructions[position].operation
        else {
            return None;
        };
        if reg >= 16 || reg != right {
            return None;
        }
        let Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(_),
            condition: Some(Condition::X64(code @ (4 | 5))),
        } = instructions[consumer_pos].operation
        else {
            return None;
        };
        let sole_consumer = instructions[position + 1..consumer_pos].iter().all(|item| {
            !matches!(
                item.operation,
                Operation::Exit { .. } | Operation::X64Cmov { .. } | Operation::X64Set { .. }
            )
        });
        sole_consumer.then_some((reg, width == Width::Double, code == 5))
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
