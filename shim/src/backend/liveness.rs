//! x64 算术标志的跨指令活跃性：被下一次完整写入覆盖、且中间没有读取的标志，
//! 其写入不进入延迟记录。这类指令仍按原语义计算目的，只是不再维护 x19–x22。
//!
//! 规则与 Box64 默认的 `BOX64_DYNAREC_SAFEFLAGS=1` 相同：访存不读取标志，访存故障时
//! 信号现场的 RFLAGS 可能是更早的值，从故障点续跑仍得到正确结果；CALL 只在前一条
//! 指令写标志时读取它们，否则视为调用约定下的死标志；只有出口需要的 64 位 RSP
//! 立即数加减不提交标志。无法分类、可能有外部效果的指令仍视为读取全部标志。
//! `writes` 是可能写入的位，决定本条自身的记录能否省略；`kills` 只列每次执行都
//! 必然覆盖的位，决定更早的写入是否被覆盖。计数可能为零的移位与旋转不改标志，
//! 因此只有 `writes` 没有 `kills`。

use super::Compiler;
use crate::ir::*;
use std::collections::HashMap;

type Index = HashMap<u64, usize, foldhash::fast::FixedState>;

const CF: u8 = 1 << 0;
const PF: u8 = 1 << 1;
const AF: u8 = 1 << 2;
const ZF: u8 = 1 << 3;
const SF: u8 = 1 << 4;
const OF: u8 = 1 << 5;
const ALL: u8 = CF | PF | AF | ZF | SF | OF;

#[derive(Clone, Copy)]
struct Effect {
    writes: u8,
    kills: u8,
    reads: u8,
}

impl Effect {
    const NONE: Self = Self {
        writes: 0,
        kills: 0,
        reads: 0,
    };
    /// 无法分类、可能产生外部效果或可能故障：不删任何活跃性，也不参与省略。
    const OPAQUE: Self = Self {
        writes: 0,
        kills: 0,
        reads: ALL,
    };
    const fn writes(writes: u8) -> Self {
        Self {
            writes,
            kills: writes,
            reads: 0,
        }
    }
    /// 计数在运行时才知道是否为零：可能写入，但不覆盖更早的写入。
    const fn counted(writes: u8, count: Value, mask: u64) -> Self {
        match count {
            Value::Immediate(count) if count & mask == 0 => Self::NONE,
            Value::Immediate(_) => Self::writes(writes),
            _ => Self {
                writes,
                kills: 0,
                reads: 0,
            },
        }
    }
}

/// 区域内的控制流：每条指令至多两个后继（外层 `None` 表示没有这条边，内层 `None` 是
/// 离开本次编译区域的边）。各次不动点迭代共用一份，不在每次迭代里按 PC 查表。
struct Flow {
    index: Index,
    successors: Vec<[Option<Option<usize>>; 2]>,
}

impl Flow {
    fn new(instructions: &[Instruction]) -> Self {
        let index: Index = instructions
            .iter()
            .enumerate()
            .map(|(position, instruction)| (instruction.pc, position))
            .collect();
        let successors = instructions
            .iter()
            .map(|instruction| {
                let edge = |pc: u64| Some(index.get(&pc).copied());
                match instruction.operation {
                    Operation::Exit {
                        kind: ExitKind::Jump,
                        target: Value::Immediate(target),
                        condition,
                    } => [
                        edge(target),
                        condition.and_then(|_| edge(instruction.next_pc())),
                    ],
                    _ => [edge(instruction.next_pc()), None],
                }
            })
            .collect();
        Self { index, successors }
    }

    /// 后继指令入口的活跃集合；离开本次编译区域的边读取 `exit`。
    fn live_out(&self, position: usize, live_in: &[u8], exit: u8) -> u8 {
        self.successors[position]
            .iter()
            .flatten()
            .fold(0, |live, next| {
                live | next.map_or(exit, |next| live_in[next])
            })
    }
}

impl Compiler {
    /// 返回（标志在被读取前必然被覆盖的写入，只经 NZCV 衔接的生产者）。
    pub(super) fn x64_flag_plan(instructions: &[Instruction]) -> (Vec<bool>, Vec<bool>) {
        let flow = Flow::new(instructions);
        // 出口（RET、间接 JMP、CALL 与离开区域的边）读取全部标志。第二遍只算区域内
        // 真实读取者，用于 RSP 立即数加减：同 Box64，出口只需要“待定”状态时不提交。
        let exits = Self::x64_live_in(instructions, &flow, ALL);
        let readers = Self::x64_live_in(instructions, &flow, 0);
        (
            Self::x64_flags_dead(instructions, &flow, &exits, &readers),
            Self::x64_flags_fused(instructions, &flow, &exits),
        )
    }

    fn x64_flags_dead(
        instructions: &[Instruction],
        flow: &Flow,
        exits: &[u8],
        readers: &[u8],
    ) -> Vec<bool> {
        instructions
            .iter()
            .enumerate()
            .map(|(position, instruction)| {
                let (live, exit) = if Self::x64_stack_adjust(&instruction.operation) {
                    (readers, 0)
                } else {
                    (exits, ALL)
                };
                let effect = Self::x64_position_effect(instructions, position, exit);
                effect.writes != 0
                    && effect.reads == 0
                    && (effect.writes & flow.live_out(position, live, exit)) == 0
                    && Self::x64_dead_emittable(&instruction.operation)
            })
            .collect()
    }

    /// 寄存器、立即数或一个内存操作数的 CMP/TEST，或写普通 GPR 的 ADD/SUB/AND/OR/XOR，
    /// 紧跟一个只读 NZCV 的消费者（块内 Jcc，或寄存器源的 32/64 位 CMOVcc），且消费者之后标志已死：
    /// 只设置 NZCV，不写延迟记录（同 Box64 的原生标志）。消费者提交前被打断时，比较
    /// 从原指令重做，带目的的生产者由结果重建记录。PF 需要结果，JP/JNP 与
    /// CMOVP/CMOVNP 不融合。
    fn x64_flags_fused(instructions: &[Instruction], flow: &Flow, live: &[u8]) -> Vec<bool> {
        let index = &flow.index;
        (0..instructions.len())
            .map(|position| {
                let instruction = &instructions[position];
                let Some(next) = instructions.get(position + 1) else {
                    return false;
                };
                let consumer = match next.operation {
                    Operation::Exit {
                        kind: ExitKind::Jump,
                        target: Value::Immediate(target),
                        condition: Some(Condition::X64(code)),
                    } => {
                        index.contains_key(&target)
                            && index.contains_key(&next.next_pc())
                            && !matches!(code & 15, 10 | 11)
                    }
                    Operation::X64Cmov {
                        condition,
                        destination: Register::Gpr(_),
                        source: Operand::Value(Value::Register(Register::Gpr(_))),
                        width: Width::Word | Width::Double,
                    } => !matches!(condition & 15, 10 | 11),
                    _ => false,
                };
                consumer
                    && (Self::x64_nzcv_compare(&instruction.operation)
                        || Self::x64_nzcv_producer(&instruction.operation))
                    && next.pc == instruction.next_pc()
                    && flow.live_out(position + 1, live, ALL) == 0
            })
            .collect()
    }

    /// 32/64 位 ADD/SUB/AND/OR/XOR 写普通 GPR：结果直接写目的。右操作数不能是目的，
    /// 消费者被打断时才能由结果反推左操作数。
    pub(super) fn x64_nzcv_producer(operation: &Operation) -> bool {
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

    fn x64_live_in(instructions: &[Instruction], flow: &Flow, exit: u8) -> Vec<u8> {
        let effects: Vec<Effect> = (0..instructions.len())
            .map(|position| Self::x64_position_effect(instructions, position, exit))
            .collect();
        let mut live_in = vec![0u8; instructions.len()];
        loop {
            let mut changed = false;
            for position in (0..instructions.len()).rev() {
                let effect = effects[position];
                let live_out = flow.live_out(position, &live_in, exit);
                let next = (live_out & !effect.kills) | effect.reads;
                if next != live_in[position] {
                    live_in[position] = next;
                    changed = true;
                }
            }
            if !changed {
                return live_in;
            }
        }
    }

    /// RET 与间接 JMP 在出口读取 `exit`。CALL 按 Box64 的规则：前一条直线指令写标志时
    /// 视为把标志传给被调用者，在出口读取；否则调用约定下标志已死。
    fn x64_position_effect(instructions: &[Instruction], position: usize, exit: u8) -> Effect {
        let instruction = &instructions[position];
        match instruction.operation {
            Operation::X64Return { .. } | Operation::X64Jump { .. } => Effect {
                writes: 0,
                kills: 0,
                reads: exit,
            },
            Operation::X64Call { .. } => {
                let passed = position.checked_sub(1).is_some_and(|previous| {
                    let previous = &instructions[previous];
                    previous.next_pc() == instruction.pc
                        && Self::x64_flag_effect(&previous.operation).writes != 0
                });
                Effect {
                    writes: 0,
                    kills: ALL,
                    reads: if passed { exit } else { 0 },
                }
            }
            ref operation => Self::x64_flag_effect(operation),
        }
    }

    /// 64 位 `ADD/SUB RSP, imm`：栈调整的标志没有编译器生成的读取者。
    fn x64_stack_adjust(operation: &Operation) -> bool {
        matches!(
            operation,
            Operation::Binary {
                kind: Binary::Add | Binary::Sub,
                destination: Some(BinaryDestination::Register(Register::Gpr(4))),
                left: Operand::Value(Value::Register(Register::Gpr(4))),
                right: Operand::Value(Value::Immediate(_)),
                width: Width::Double,
                flags: Flags::X64,
            }
        )
    }

    fn x64_flag_effect(operation: &Operation) -> Effect {
        use Operation::*;
        let register = |operand: &Operand| matches!(operand, Operand::Value(_));
        match operation {
            // 内存操作数只在读写成功后才提交标志；故障时整条重做。
            Binary {
                flags: Flags::X64, ..
            } => Effect::writes(ALL),
            X64Unary {
                kind,
                destination: Operand::Value(_),
                ..
            } => match kind {
                UnaryKind::Inc | UnaryKind::Dec => Effect::writes(ALL & !CF),
                UnaryKind::Neg => Effect::writes(ALL),
                UnaryKind::Not => Effect::NONE,
            },
            X64Shift {
                destination: Operand::Value(_),
                count: count @ (Value::Immediate(_) | Value::Register(_)),
                width,
                ..
            } => {
                // SHL/SHR/SAR 不定义 AF；少列只会让保留更多。
                Effect::counted(CF | PF | ZF | SF | OF, *count, Self::x64_count_mask(*width))
            }
            X64Rotate {
                kind,
                destination: Operand::Value(_),
                count,
                width,
            } => {
                // 旋转只替换 CF/OF，其余标志原样穿过：它们是否活跃完全由后继决定。
                // 通过 CF 的窄旋转按位宽+1 取模，有效计数为零时同样不改标志。
                let mut effect = match (kind, *count, width) {
                    (
                        RotateKind::CarryLeft | RotateKind::CarryRight,
                        Value::Immediate(count),
                        Width::Byte | Width::Half,
                    ) if (count & 31) % (u64::from(width.bits()) + 1) == 0 => Effect::NONE,
                    _ => Effect::counted(CF | OF, *count, Self::x64_count_mask(*width)),
                };
                if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
                    effect.reads = CF;
                }
                effect
            }
            X64DoubleShift {
                destination: Operand::Value(_),
                count,
                width,
                ..
            } => Effect::counted(CF | PF | ZF | SF | OF, *count, Self::x64_count_mask(*width)),
            X64CarryBinary {
                destination,
                left,
                right,
                ..
            } if register(destination) && register(left) && register(right) => Effect {
                writes: ALL,
                kills: ALL,
                reads: CF,
            },
            X64Multiply { left, right, .. } if register(left) && register(right) => {
                Effect::writes(CF | OF)
            }
            X64BitCount {
                source: Operand::Value(_),
                ..
            } => Effect::writes(ZF | CF),
            X64BitTest {
                destination: Operand::Value(_),
                ..
            } => Effect::writes(CF),
            X64Set { condition, .. } => Effect {
                writes: 0,
                kills: 0,
                reads: Self::x64_flag_mask_for(*condition),
            },
            X64Cmov {
                condition,
                source: Operand::Value(_),
                ..
            } => Effect {
                writes: 0,
                kills: 0,
                reads: Self::x64_flag_mask_for(*condition),
            },
            X64PushFlags { .. } => Effect {
                writes: 0,
                kills: 0,
                reads: ALL,
            },
            Exit {
                kind: ExitKind::Jump,
                condition,
                ..
            } => Effect {
                writes: 0,
                kills: 0,
                reads: condition.map_or(0, |condition| match condition {
                    Condition::X64(code) => Self::x64_flag_mask_for(code),
                    // Zero/Bit 读取的是寄存器或立即数，A64 条件读取 NZCV。
                    Condition::Zero { .. } | Condition::Bit { .. } | Condition::A64(_) => 0,
                }),
            },
            // 纯寄存器操作与普通访存不读写标志。
            Load { .. }
            | Store { .. }
            | SimdMemory { .. }
            | VexMemory { .. }
            | X64Push { .. }
            | X64Pop { .. }
            | X64Leave { .. }
            | Move { .. }
            | Extend { .. }
            | Address { .. }
            | TlsRead { .. }
            | TlsWrite { .. }
            | Nop
            | Pause
            | X64Cpuid
            | X64Rdtsc
            | X64Xgetbv
            | X64FpInit
            | X64SignFill { .. }
            | X64Byteswap { .. }
            | X64ZeroUpper { .. }
            | X64DirectionFlag { .. }
            | Vector(_)
            | Vex { .. } => Effect::NONE,
            X64ShiftX {
                source: Operand::Value(_),
                ..
            }
            | X64Mulx {
                source: Operand::Value(_),
                ..
            }
            | X64BitPermute {
                mask: Operand::Value(_),
                ..
            }
            | X64Crc32 {
                source: Operand::Value(_),
                ..
            } => Effect::NONE,
            _ => Effect::OPAQUE,
        }
    }

    /// x86 先把移位与旋转计数截成 5 位（64 位操作数为 6 位）。
    pub(super) const fn x64_count_mask(width: Width) -> u64 {
        if matches!(width, Width::Double) {
            63
        } else {
            31
        }
    }

    fn x64_flag_mask_for(condition: u8) -> u8 {
        match condition & 15 {
            0 | 1 => OF,
            2 | 3 => CF,
            4 | 5 => ZF,
            6 | 7 => CF | ZF,
            8 | 9 => SF,
            10 | 11 => PF,
            12 | 13 => SF | OF,
            _ => ZF | SF | OF,
        }
    }

    /// 省略发射已实现的形态；发射器按同一判定选择路径，其余形态保留记录。
    pub(super) fn x64_dead_emittable(operation: &Operation) -> bool {
        let plain = |register: &Register| matches!(register, Register::Gpr(index) if *index < 16);
        match operation {
            Operation::Binary {
                destination,
                left,
                right,
                flags: Flags::X64,
                ..
            } => {
                let destination = match destination {
                    None | Some(BinaryDestination::LeftMemory) => true,
                    Some(BinaryDestination::Register(register)) => plain(register),
                };
                // 内存操作数照常读写（保留故障与跨页写探测），只省略记录。
                destination
                    && (matches!(left, Operand::Value(_)) || matches!(right, Operand::Value(_)))
            }
            Operation::X64Unary {
                destination: Operand::Value(Value::Register(register)),
                ..
            } => plain(register),
            Operation::X64Multiply {
                destination: Some(register),
                left: Operand::Value(_),
                right: Operand::Value(_),
                ..
            } => plain(register),
            Operation::X64Shift {
                destination: Operand::Value(Value::Register(register)),
                count,
                ..
            }
            | Operation::X64Rotate {
                kind: RotateKind::Left | RotateKind::Right,
                destination: Operand::Value(Value::Register(register)),
                count,
                ..
            } => {
                plain(register)
                    && match count {
                        Value::Immediate(_) => true,
                        Value::Register(register) => plain(register),
                        _ => false,
                    }
            }
            _ => false,
        }
    }
}
