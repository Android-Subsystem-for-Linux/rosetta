//! x64 算术标志的跨指令活跃性：被下一次完整写入覆盖、且中间没有读取的标志，
//! 其写入不进入延迟记录。这类指令仍按原语义计算目的，只是不再维护 x19–x22。
//!
//! 读取一律向上近似：任何可能存在外部效果或无法分类的指令都视为读取全部标志，
//! 因此前面最近的写入不会被错误地省略。`writes` 是可能写入的位，决定本条自身
//! 的记录能否省略；`kills` 只列每次执行都必然覆盖的位，决定更早的写入是否被
//! 覆盖。计数可能为零的移位与旋转不改标志，因此只有 `writes` 没有 `kills`。

use super::Compiler;
use crate::ir::*;
use std::collections::HashMap;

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

impl Compiler {
    pub(super) fn x64_flags_dead(instructions: &[Instruction]) -> Vec<bool> {
        let index: HashMap<u64, usize> = instructions
            .iter()
            .enumerate()
            .map(|(position, instruction)| (instruction.pc, position))
            .collect();
        let mut live_in = vec![0u8; instructions.len()];
        loop {
            let mut changed = false;
            for position in (0..instructions.len()).rev() {
                let effect = Self::x64_flag_effect(&instructions[position].operation);
                let live_out = Self::x64_live_out(&instructions[position], &index, &live_in);
                let next = (live_out & !effect.kills) | effect.reads;
                if next != live_in[position] {
                    live_in[position] = next;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        instructions
            .iter()
            .map(|instruction| {
                let effect = Self::x64_flag_effect(&instruction.operation);
                effect.writes != 0
                    && effect.reads == 0
                    && (effect.writes & Self::x64_live_out(instruction, &index, &live_in)) == 0
                    && Self::x64_dead_emittable(&instruction.operation)
            })
            .collect()
    }

    /// 后继指令入口的活跃集合；离开本次编译区域的边读取全部标志。
    fn x64_live_out(instruction: &Instruction, index: &HashMap<u64, usize>, live_in: &[u8]) -> u8 {
        let mut live = 0u8;
        if let Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target),
            condition,
        } = instruction.operation
        {
            if let Some(&position) = index.get(&target) {
                live |= live_in[position];
            } else {
                return ALL;
            }
            if condition.is_some() {
                match index.get(&instruction.next_pc()) {
                    Some(&position) => live |= live_in[position],
                    None => return ALL,
                }
            }
            return live;
        }
        match index.get(&instruction.next_pc()) {
            Some(&position) => live_in[position],
            None => ALL,
        }
    }

    fn x64_flag_effect(operation: &Operation) -> Effect {
        use Operation::*;
        let register = |operand: &Operand| matches!(operand, Operand::Value(_));
        match operation {
            Binary {
                left,
                right,
                flags: Flags::X64,
                ..
            } if register(left) && register(right) => Effect::writes(ALL),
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
            // 纯寄存器操作不读写标志，也不会有外部效果。
            Move { .. }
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
                    None => true,
                    Some(BinaryDestination::Register(register)) => plain(register),
                    Some(BinaryDestination::LeftMemory) => false,
                };
                destination
                    && matches!(left, Operand::Value(_))
                    && matches!(right, Operand::Value(_))
            }
            Operation::X64Unary {
                destination: Operand::Value(Value::Register(register)),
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
