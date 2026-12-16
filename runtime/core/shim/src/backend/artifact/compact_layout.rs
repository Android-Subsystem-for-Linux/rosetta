//! 位置无关的紧凑恢复布局：原地将全部 guest PC 字段转为相对入口的有符号 ZigZag 偏移。
#![forbid(unsafe_code)]

use crate::{
    ir::Value,
    recovery::{
        BinaryCompletion, Layout, Location, RecoveryError, VectorCompletion, X64AtomicCompletion,
        X64AtomicKind, X64FlagsResult,
    },
};

/// 有符号 PC 偏移：`pc - origin` 必须能无损表示为 `i64`。
pub(super) fn checked_delta(origin: u64, pc: u64) -> Option<i64> {
    i64::try_from(i128::from(pc) - i128::from(origin)).ok()
}

pub(super) fn encode_pc(entry: u64, pc: u64) -> Result<i64, RecoveryError> {
    checked_delta(entry, pc).ok_or(RecoveryError::Encoding)
}

pub(super) fn decode_pc(entry: u64, delta: i64) -> Result<u64, RecoveryError> {
    entry
        .checked_add_signed(delta)
        .ok_or(RecoveryError::Encoding)
}

pub(super) fn zigzag_encode(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

pub(super) fn zigzag_decode(bits: u64) -> i64 {
    ((bits >> 1) as i64) ^ -((bits & 1) as i64)
}

/// 将 `Layout` 内全部绝对 guest PC 转为相对 `entry` 的 ZigZag 偏移（与 `postcard` 的 `i64` 线格式同长）。
pub(super) fn encode_layout(entry: u64, layout: &Layout) -> Result<Layout, RecoveryError> {
    let mut compact = layout.clone();
    visit_layout(&mut compact, &mut |pc| {
        *pc = zigzag_encode(encode_pc(entry, *pc)?);
        Ok(())
    })?;
    Ok(compact)
}

/// 按目标入口 `entry` 还原紧凑布局中的全部 guest PC，溢出或下溢返回 `RecoveryError::Encoding`。
pub(super) fn decode_layout(entry: u64, mut layout: Layout) -> Result<Layout, RecoveryError> {
    visit_layout(&mut layout, &mut |bits| {
        *bits = decode_pc(entry, zigzag_decode(*bits))?;
        Ok(())
    })?;
    Ok(layout)
}

fn visit_location(
    location: &mut Location,
    visit: &mut impl FnMut(&mut u64) -> Result<(), RecoveryError>,
) -> Result<(), RecoveryError> {
    match location {
        Location::GuestPc(pc) => visit(pc),
        Location::Hardware(_)
        | Location::GuestAddress(_)
        | Location::Displaced { .. }
        | Location::VectorLane { .. }
        | Location::Partial { .. }
        | Location::X64Conditional { .. }
        | Location::Frame(_)
        | Location::Constant(_) => Ok(()),
    }
}

fn visit_value(
    value: &mut Value,
    visit: &mut impl FnMut(&mut u64) -> Result<(), RecoveryError>,
) -> Result<(), RecoveryError> {
    match value {
        Value::GuestPc(pc) => visit(pc),
        Value::Register(_) | Value::Immediate(_) => Ok(()),
    }
}

fn visit_vector_completion(
    completion: &mut VectorCompletion,
    visit: &mut impl FnMut(&mut u64) -> Result<(), RecoveryError>,
) -> Result<(), RecoveryError> {
    match completion {
        VectorCompletion::Shift {
            count: location, ..
        }
        | VectorCompletion::ScalarResult {
            invalid: location, ..
        }
        | VectorCompletion::InsertGeneral {
            value: location, ..
        }
        | VectorCompletion::FpResult {
            status: location, ..
        } => visit_location(location, visit),
        VectorCompletion::ToInteger { value, status, .. } => {
            visit_location(value, visit)?;
            visit_location(status, visit)
        }
        VectorCompletion::ShiftLanes { .. }
        | VectorCompletion::Mask { .. }
        | VectorCompletion::Compare { .. }
        | VectorCompletion::Convert { .. }
        | VectorCompletion::Shuffle { .. }
        | VectorCompletion::Move { .. }
        | VectorCompletion::Broadcast { .. }
        | VectorCompletion::Reciprocal { .. }
        | VectorCompletion::Insert { .. }
        | VectorCompletion::Binary { .. }
        | VectorCompletion::Unary { .. }
        | VectorCompletion::Select { .. }
        | VectorCompletion::Widen { .. }
        | VectorCompletion::Test { .. } => Ok(()),
    }
}

fn visit_atomic_completion(
    atomic: &mut X64AtomicCompletion,
    visit: &mut impl FnMut(&mut u64) -> Result<(), RecoveryError>,
) -> Result<(), RecoveryError> {
    let X64AtomicCompletion {
        pc,
        next_pc,
        kind,
        outcome: _,
        width: _,
    } = atomic;
    visit(pc)?;
    visit(next_pc)?;
    match kind {
        X64AtomicKind::Binary { right, .. } | X64AtomicKind::Carry { right, .. } => {
            visit_value(right, visit)
        }
        X64AtomicKind::Xadd { .. }
        | X64AtomicKind::Cmpxchg { .. }
        | X64AtomicKind::Xchg { .. }
        | X64AtomicKind::Unary { .. }
        | X64AtomicKind::BitTest { .. }
        | X64AtomicKind::Cmpxchg8b { .. }
        | X64AtomicKind::Cmpxchg16b { .. } => Ok(()),
    }
}

fn visit_layout(
    layout: &mut Layout,
    visit: &mut impl FnMut(&mut u64) -> Result<(), RecoveryError>,
) -> Result<(), RecoveryError> {
    let Layout {
        bindings,
        tls,
        saved_vectors: _,
        complete_binary,
        complete_vector,
        complete_mmx: _,
        complete_atomic,
        fpcr,
        fpsr,
        preserve_deferred: _,
        fault_flags: _,
        x64_flags,
    } = layout;
    for binding in bindings {
        visit_location(&mut binding.location, visit)?;
    }
    for (_, location) in tls {
        visit_location(location, visit)?;
    }
    if let Some(binary) = complete_binary.as_deref_mut() {
        let BinaryCompletion {
            kind: _,
            destination: _,
            left,
            right,
            width: _,
            flags: _,
        } = binary;
        visit_location(left, visit)?;
        visit_location(right, visit)?;
    }
    if let Some(vector) = complete_vector.as_deref_mut() {
        visit_vector_completion(vector, visit)?;
    }
    if let Some(atomic) = complete_atomic.as_deref_mut() {
        visit_atomic_completion(atomic, visit)?;
    }
    if let Some(location) = fpcr {
        visit_location(location, visit)?;
    }
    if let Some(location) = fpsr {
        visit_location(location, visit)?;
    }
    if let Some(flags) = x64_flags.as_deref_mut() {
        let X64FlagsResult {
            kind: _,
            width: _,
            result,
            right,
        } = flags;
        visit_location(result, visit)?;
        visit_location(right, visit)?;
    }
    Ok(())
}
