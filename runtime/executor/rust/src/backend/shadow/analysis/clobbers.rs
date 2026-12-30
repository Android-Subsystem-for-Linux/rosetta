//! x64 共享暂存槽（`x25`/`x26`）的逐操作破坏位图分析。
use crate::{ir::*, target::X64FastRound};

pub(in crate::backend::shadow) const CLOBBER_X25: u8 = 1 << 0;
pub(in crate::backend::shadow) const CLOBBER_X26: u8 = 1 << 1;
const CLOBBER_BOTH: u8 = CLOBBER_X25 | CLOBBER_X26;

/// x64 共享暂存槽（`x25`/`x26`）的逐寄存器破坏位图：`CLOBBER_X25` 表示可能写 `x25`，
/// `CLOBBER_X26` 表示可能写 `x26`。仅放行经逐发射器核实不触碰对应寄存器的操作，
/// 其余保守视作破坏（发射后仍由 `Shadows::verify` 在真实机器码上兜底核对）。
pub(in crate::backend::shadow) fn x64_scratch_clobbers(
    operation: &Operation,
    dead_flags: bool,
    fused: bool,
    fast_nan: bool,
    fast_round: X64FastRound,
    native_crc: bool,
) -> u8 {
    match operation {
        Operation::Binary {
            destination,
            left,
            right,
            ..
        } => binary_scratch_clobbers(*destination, left, right, dead_flags, fused),
        Operation::X64Unary {
            kind: UnaryKind::Inc | UnaryKind::Dec,
            destination,
            ..
        } => {
            let dead = dead_flags
                && matches!(
                    destination,
                    Operand::Value(Value::Register(Register::Gpr(0..=15)))
                );
            if fused || dead { 0 } else { CLOBBER_X26 }
        }
        Operation::X64CarryBinary { .. } => CLOBBER_X26,
        Operation::X64Crc32 { .. } if !native_crc => CLOBBER_BOTH,
        Operation::X64Crc32 { destination, .. }
            if !matches!(destination, Register::Gpr(0..=15)) =>
        {
            CLOBBER_X25
        }
        Operation::X64BitTest {
            kind: BitTestKind::Test,
            ..
        } => CLOBBER_X25,
        Operation::Vector(vector) => {
            vector_scratch_clobbers(vector, false, fused, fast_nan, fast_round)
        }
        Operation::Vex { operation, wide } => {
            vector_scratch_clobbers(operation, *wide, fused, fast_nan, fast_round)
        }
        Operation::X64Crc32 { .. }
        | Operation::X64Unary {
            kind: UnaryKind::Not | UnaryKind::Neg,
            ..
        }
        | Operation::Load { .. }
        | Operation::Store { .. }
        | Operation::Prefetch { .. }
        | Operation::SimdMemory { .. }
        | Operation::VexMemory { .. }
        | Operation::TlsRead { .. }
        | Operation::TlsWrite { .. }
        | Operation::Move { .. }
        | Operation::Extend { .. }
        | Operation::Address { .. }
        | Operation::X64Cmov { .. }
        | Operation::X64Set { .. }
        | Operation::X64Push { .. }
        | Operation::X64Pop { .. }
        | Operation::X64PushFlags { .. }
        | Operation::X64PopFlags { .. }
        | Operation::X64Leave { .. }
        | Operation::X64Shift { .. }
        | Operation::X64Multiply { .. }
        | Operation::X64BitCount { .. }
        | Operation::X64Bmi { .. }
        | Operation::X64ShiftX { .. }
        | Operation::X64Call { .. }
        | Operation::X64Jump { .. }
        | Operation::X64Return { .. }
        | Operation::X64DirectionFlag { .. }
        | Operation::X64SignFill { .. }
        | Operation::X64Byteswap { .. }
        | Operation::X64Movbe { .. }
        | Operation::X64Rdtsc
        | Operation::X64Rdtscp
        | Operation::X64Clflush { .. }
        | Operation::X64ZeroUpper { .. }
        | Operation::Exit {
            kind: ExitKind::Jump | ExitKind::Fallthrough,
            ..
        }
        | Operation::Pause
        | Operation::Nop => 0,
        _ => CLOBBER_BOTH,
    }
}

fn binary_scratch_clobbers(
    destination: Option<BinaryDestination>,
    left: &Operand,
    right: &Operand,
    dead_flags: bool,
    fused: bool,
) -> u8 {
    if fused {
        return 0;
    }
    let other = match (left, right) {
        (Operand::Value(_), Operand::Value(_)) => return 0,
        (Operand::Memory(_), Operand::Value(other))
        | (Operand::Value(other), Operand::Memory(_)) => other,
        _ => return CLOBBER_BOTH,
    };
    let writes_x25 = if destination == Some(BinaryDestination::LeftMemory) {
        dead_flags
            && !matches!(
                other,
                Value::Register(Register::Gpr(0..=15) | Register::Zero) | Value::Immediate(0)
            )
    } else {
        !matches!(
            other,
            Value::Register(Register::Gpr(0..=15)) | Value::Immediate(_)
        ) || (dead_flags && matches!(other, Value::Immediate(_)))
    };
    if writes_x25 { CLOBBER_X25 } else { 0 }
}

fn vector_scratch_clobbers(
    vector: &VectorOp,
    wide: bool,
    fused: bool,
    fast_nan: bool,
    fast_round: X64FastRound,
) -> u8 {
    use VectorOp::*;
    let f2i = fast_round.float_to_integer();
    let both_if_wide = if wide { CLOBBER_BOTH } else { CLOBBER_X25 };
    match vector {
        FpBinary {
            kind: VectorFpBinary::Min | VectorFpBinary::Max,
            ..
        } if !fast_nan => CLOBBER_BOTH,
        Predicate { .. } if !fast_nan => CLOBBER_X25,
        Convert {
            to: Width::Word, ..
        } if !(fast_nan && f2i) => CLOBBER_BOTH,
        PackedConvert { kind, .. } => match kind {
            VectorPackedConvert::DwordsToSingles | VectorPackedConvert::DwordsToDoubles => {
                if fast_round.integer_to_float() {
                    0
                } else {
                    both_if_wide
                }
            }
            VectorPackedConvert::SinglesToDoubles => {
                if fast_nan {
                    0
                } else {
                    both_if_wide
                }
            }
            VectorPackedConvert::HalfsToSingles => {
                if fast_nan {
                    0
                } else {
                    CLOBBER_BOTH
                }
            }
            VectorPackedConvert::DoublesToSingles => {
                if fast_nan && fast_round.float_to_integer() {
                    0
                } else {
                    both_if_wide
                }
            }
        },
        Fma { .. } if !fast_nan => CLOBBER_BOTH,
        FromInteger { source, .. }
            if !matches!(
                source,
                Operand::Value(
                    Value::Register(Register::Gpr(0..=15) | Register::Zero) | Value::Immediate(0)
                )
            ) =>
        {
            CLOBBER_X25
        }
        ToInteger { .. } if f2i => CLOBBER_X25,
        ToPackedInteger { .. } if !f2i => CLOBBER_BOTH,
        Round { control, .. } if !f2i => {
            (if control & 8 == 0 { CLOBBER_X25 } else { 0 }) | (if wide { CLOBBER_X26 } else { 0 })
        }
        Compare { .. } => {
            if fused {
                0
            } else {
                CLOBBER_X25
            }
        }
        Mask { .. } => {
            if wide {
                CLOBBER_BOTH
            } else {
                CLOBBER_X26
            }
        }
        Test { .. } => both_if_wide,
        ToInteger { .. } | MinMax { .. } | Hash { .. } => CLOBBER_BOTH,
        // 其余向量操作经逐发射器核实仅用 v16..v31 与 x16..x24，不写 x25/x26。
        _ => 0,
    }
}
