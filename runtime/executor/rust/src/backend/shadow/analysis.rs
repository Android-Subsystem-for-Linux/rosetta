//! 基址影子的 IR 级读写与控制流分析（同时支持 A64 与 x64）。
mod clobbers;

pub(super) use clobbers::{CLOBBER_X25, CLOBBER_X26, x64_scratch_clobbers};

use super::super::aliases::Aliases;
use crate::{ir::*, source::Isa};
use std::collections::HashMap;

pub(super) type Index = HashMap<u64, usize, foldhash::fast::FixedState>;

/// 区域内向后的转移界出一个循环；嵌套越深权重越大。
pub(super) fn weights(successors: &[[Option<usize>; 2]]) -> Vec<i64> {
    let mut depth = vec![0i32; successors.len() + 1];
    for (position, next) in successors.iter().enumerate() {
        for &next in next.iter().flatten() {
            if next <= position {
                depth[next] += 1;
                depth[position + 1] -= 1;
            }
        }
    }
    let mut nesting = 0;
    (0..successors.len())
        .map(|position| {
            nesting += depth[position];
            1i64 << (3 * nesting.clamp(0, 3))
        })
        .collect()
}

/// 区域内的 guest 后继：直接转移、A64 区域内 `local_call` 目标与顺序落空；其余离场。
pub(super) fn successors(
    isa: Isa,
    instruction: &Instruction,
    index: &Index,
    continuations: &[u64],
) -> [Option<usize>; 2] {
    let (target, falls_through) = match instruction.operation {
        Operation::Exit {
            kind: ExitKind::Jump,
            target,
            condition,
        } => (Some(target), condition.is_some()),
        Operation::Exit {
            kind: ExitKind::Call,
            target: Value::Immediate(target),
            condition: None,
        } if isa == Isa::A64 && continuations.binary_search(&instruction.next_pc()).is_ok() => {
            (Some(Value::Immediate(target)), false)
        }
        Operation::Exit { .. } => (None, false),
        Operation::X64Jump {
            target: Operand::Value(target),
        }
        | Operation::X64Call {
            target: Operand::Value(target),
        } => (Some(target), false),
        Operation::X64Jump { .. } | Operation::X64Call { .. } | Operation::X64Return { .. } => {
            (None, false)
        }
        Operation::X86(X86Operation::Loop { target, .. }) => (Some(Value::Immediate(target)), true),
        _ => (None, true),
    };
    let target = match target {
        Some(Value::Immediate(target)) => index.get(&target).copied(),
        _ => None,
    };
    let next = falls_through
        .then(|| index.get(&instruction.next_pc_for(isa)).copied())
        .flatten();
    [target, next]
}

/// 返回该地址基址对应的硬件 GPR 号（无 32 位截断与段基址）。
pub(super) fn candidate(isa: Isa, address: &Address, aliases: &Aliases) -> Option<u8> {
    if address.address_width != AddressWidth::Bits64 || address.segment.is_some() {
        return None;
    }
    let Value::Register(register) = address.base else {
        return None;
    };
    match isa {
        Isa::X64 => match register {
            Register::Gpr(base) if base < 16 => Some(base),
            _ => None,
        },
        Isa::X86 => None,
        Isa::A64 => aliases.hardware_gpr(register),
    }
}

fn register_bit(isa: Isa, register: Register, aliases: &Aliases) -> u32 {
    match isa {
        Isa::X64 => match register {
            Register::Gpr(index) | Register::HighByte(index) if index < 16 => 1 << index,
            _ => 0,
        },
        Isa::X86 => match register {
            Register::Gpr(index) | Register::HighByte(index) if index < 8 => 1 << index,
            _ => 0,
        },
        Isa::A64 => aliases.hardware_gpr(register).map_or(0, |hw| 1 << hw),
    }
}

/// 用影子能省掉窗口加法的基址硬件寄存器位图。`[X27, Xhw]` 已是一条指令的
/// 普通载入/存储不计；成对访存无寄存器偏移形式，位移 0 同样受益。
pub(super) fn uses(isa: Isa, operation: &Operation, aliases: &Aliases) -> u32 {
    let memory_base = |operand: &Operand| match operand {
        Operand::Memory(address) => candidate(isa, address, aliases).map_or(0, |b| 1u32 << b),
        Operand::Value(_) => 0,
    };
    let mut bases = 0u32;
    match operation {
        Operation::Load {
            address: MemoryAddress::Offset(address),
            ..
        }
        | Operation::Store {
            address: MemoryAddress::Offset(address),
            ..
        }
        | Operation::Prefetch { address, .. } => {
            if let Some(base) = candidate(isa, address, aliases)
                && (address.displacement != 0 || address.index.is_some())
            {
                bases |= 1 << base;
            }
        }
        Operation::LoadPair {
            address: MemoryAddress::Offset(address),
            width,
            ..
        }
        | Operation::StorePair {
            address: MemoryAddress::Offset(address),
            width,
            ..
        } => {
            let scale = i64::from(width.bits() / 8);
            if let Some(base) = candidate(isa, address, aliases)
                && address.index.is_none()
                && address.displacement % scale == 0
                && (-64..=63).contains(&(address.displacement / scale))
            {
                bases |= 1 << base;
            }
        }
        Operation::SimdMemory {
            address: MemoryAddress::Offset(address),
            ..
        } => {
            if let Some(base) = candidate(isa, address, aliases)
                && (isa == Isa::X64 || address.displacement != 0 || address.index.is_some())
            {
                bases |= 1 << base;
            }
        }
        Operation::Binary { left, right, .. } | Operation::X64Multiply { left, right, .. } => {
            bases = memory_base(left) | memory_base(right);
        }
        Operation::X64Shift {
            destination: operand,
            ..
        }
        | Operation::X64Rotate {
            destination: operand,
            ..
        }
        | Operation::X64Unary {
            destination: operand,
            ..
        }
        | Operation::X64Set {
            destination: operand,
            ..
        }
        | Operation::X64Crc32 {
            source: operand, ..
        }
        | Operation::X64BitCount {
            source: operand, ..
        }
        | Operation::X64Cmov {
            source: operand, ..
        }
        | Operation::X64Jump { target: operand } => bases = memory_base(operand),
        Operation::Vector(vector)
        | Operation::Vex {
            operation: vector, ..
        } => {
            if let Some(address) = vector_address(vector) {
                bases = memory_base(&Operand::Memory(address));
            }
        }
        Operation::VexMemory { address, .. } | Operation::X64Clflush { address } => {
            bases = memory_base(&Operand::Memory(*address));
        }
        _ => {}
    }
    bases
}

fn vector_address(vector: &VectorOp) -> Option<Address> {
    let source = match *vector {
        VectorOp::PackedConvert { source, .. }
        | VectorOp::Duplicate { source, .. }
        | VectorOp::Broadcast { source, .. }
        | VectorOp::PermuteWithin {
            indices: source, ..
        }
        | VectorOp::Permute32 { source, .. }
        | VectorOp::Permute64 { source, .. }
        | VectorOp::Convert { source, .. }
        | VectorOp::ToInteger { source, .. }
        | VectorOp::ToPackedInteger { source, .. }
        | VectorOp::Shuffle { source, .. }
        | VectorOp::CryptoUnary { source, .. }
        | VectorOp::Unary { source, .. }
        | VectorOp::FpUnary { source, .. }
        | VectorOp::Round { source, .. }
        | VectorOp::Widen { source, .. }
        | VectorOp::Permute128 { right: source, .. }
        | VectorOp::Insert128 { right: source, .. }
        | VectorOp::Compare { right: source, .. }
        | VectorOp::Predicate { right: source, .. }
        | VectorOp::MinMax { right: source, .. }
        | VectorOp::Binary { right: source, .. }
        | VectorOp::CryptoBinary { right: source, .. }
        | VectorOp::Hash { right: source, .. }
        | VectorOp::FpBinary { right: source, .. }
        | VectorOp::DotProduct { right: source, .. }
        | VectorOp::InsertFloat { source, .. }
        | VectorOp::Fma { third: source, .. }
        | VectorOp::Select { right: source, .. }
        | VectorOp::Test { right: source, .. }
        | VectorOp::Shift {
            count: VectorCount::Source(source) | VectorCount::Lanes(source),
            ..
        } => source,
        VectorOp::FromInteger {
            source: Operand::Memory(address),
            ..
        }
        | VectorOp::InsertGeneral {
            source: Operand::Memory(address),
            ..
        }
        | VectorOp::ExtractGeneral {
            destination: Operand::Memory(address),
            ..
        }
        | VectorOp::Extract128 {
            destination: VectorDestination::Memory(address),
            ..
        }
        | VectorOp::MaskMemory { address, .. }
        | VectorOp::PartialMemory { address, .. } => return Some(address),
        _ => return None,
    };
    match source {
        VectorSource::Memory { address, .. } => Some(address),
        VectorSource::Register(_) => None,
    }
}

/// 可能改写的基址硬件寄存器位图（A64/x64 共用）；漏报由发射后机器码校验兜底。
pub(super) fn writes(isa: Isa, operation: &Operation, aliases: &Aliases) -> u32 {
    const RAX: u32 = 1;
    const RCX: u32 = 1 << 1;
    const RDX: u32 = 1 << 2;
    const RBX: u32 = 1 << 3;
    const RSP: u32 = 1 << 4;
    const RBP: u32 = 1 << 5;
    const STRING: u32 = RAX | RCX | 1 << 6 | 1 << 7;
    let reg = |register: &Register| register_bit(isa, *register, aliases);
    let operand = |operand: &Operand| match operand {
        Operand::Value(Value::Register(value)) => reg(value),
        _ => 0,
    };
    let addr_wb = |address: &MemoryAddress| match address {
        MemoryAddress::Indexed { base, .. } => reg(base),
        MemoryAddress::Offset(_) => 0,
    };
    match operation {
        Operation::A64 {
            registers, writes, ..
        } => registers
            .iter()
            .enumerate()
            .fold(0u32, |mask, (slot, register)| match register {
                Some(r) if writes & (1 << slot) != 0 => mask | reg(r),
                _ => mask,
            }),
        Operation::Load {
            destination,
            address,
            ..
        } => reg(destination) | addr_wb(address),
        Operation::LoadPair {
            destinations,
            address,
            ..
        } => reg(&destinations[0]) | reg(&destinations[1]) | addr_wb(address),
        Operation::ExclusiveLoadPair { destinations, .. } => {
            reg(&destinations[0]) | reg(&destinations[1])
        }
        Operation::Store { address, .. }
        | Operation::StorePair { address, .. }
        | Operation::SimdMemory { address, .. } => addr_wb(address),
        Operation::SimdStructure { base, advance, .. } => {
            if advance.is_some() {
                reg(base)
            } else {
                0
            }
        }
        Operation::CompareSwap { expected, .. } => reg(expected),
        Operation::ExclusiveStore { status, .. } | Operation::ExclusiveStorePair { status, .. } => {
            reg(status)
        }
        Operation::AtomicRmw { destination, .. }
        | Operation::ExclusiveLoad { destination, .. }
        | Operation::TlsRead { destination, .. }
        | Operation::Move { destination, .. }
        | Operation::Extend { destination, .. }
        | Operation::Address { destination, .. }
        | Operation::X64Cmov { destination, .. }
        | Operation::X64Crc32 { destination, .. }
        | Operation::X64BitCount { destination, .. }
        | Operation::X64Bmi { destination, .. }
        | Operation::X64ShiftX { destination, .. }
        | Operation::X64Byteswap { destination, .. }
        | Operation::X64BitPermute { destination, .. } => reg(destination),
        Operation::Vector(vector)
        | Operation::Vex {
            operation: vector, ..
        } => match vector {
            VectorOp::ToInteger { destination, .. }
            | VectorOp::ToGeneral { destination, .. }
            | VectorOp::Mask { destination, .. } => reg(destination),
            VectorOp::ExtractGeneral { destination, .. } => operand(destination),
            _ => 0,
        },
        Operation::Binary { destination, .. } => match destination {
            Some(BinaryDestination::Register(destination)) => reg(destination),
            _ => 0,
        },
        Operation::X64Shift { destination, .. }
        | Operation::X64Rotate { destination, .. }
        | Operation::X64Unary { destination, .. }
        | Operation::X64Set { destination, .. }
        | Operation::X64CarryBinary { destination, .. }
        | Operation::X64DoubleShift { destination, .. }
        | Operation::X64BitTest { destination, .. }
        | Operation::X64Movbe { destination, .. }
        | Operation::Mmx(MmxOperation::Store { destination, .. }) => operand(destination),
        Operation::X64Xadd {
            destination,
            source,
            ..
        }
        | Operation::X64Xchg {
            destination,
            source,
            ..
        } => operand(destination) | reg(source),
        Operation::X64Cmpxchg { destination, .. } => operand(destination) | RAX,
        Operation::X64Multiply { destination, .. } => destination.as_ref().map_or(RAX | RDX, reg),
        Operation::X64Mulx { high, low, .. } => reg(high) | reg(low),
        Operation::X64Divide { .. }
        | Operation::X64Rdtsc
        | Operation::X64Xgetbv
        | Operation::X64SignFill { .. }
        | Operation::X64Cmpxchg8b { .. }
        | Operation::X64Cmpxchg16b { .. } => RAX | RDX,
        Operation::X64Rdtscp => RAX | RCX | RDX,
        Operation::X64Cpuid => RAX | RBX | RCX | RDX,
        Operation::X64Pop { destination, .. } => RSP | operand(destination),
        Operation::X64Push { .. }
        | Operation::X64PushFlags { .. }
        | Operation::X64PopFlags { .. }
        | Operation::X64Call { .. }
        | Operation::X64Return { .. } => RSP,
        Operation::X64Leave { .. } => RSP | RBP,
        Operation::X64String { .. } | Operation::X64CompareString { .. } => STRING,
        Operation::Exit {
            kind: ExitKind::Call,
            ..
        } if isa == Isa::A64 => reg(&Register::Gpr(30)),
        Operation::X86(op) => match op {
            X86Operation::CarryFlag(_) | X86Operation::Sahf | X86Operation::WriteSegment { .. } => {
                0
            }
            X86Operation::Lahf | X86Operation::Xlat { .. } | X86Operation::Bcd(_) => RAX,
            X86Operation::Loop { .. } => RCX,
            X86Operation::PushAll { .. }
            | X86Operation::PushSegment { .. }
            | X86Operation::PopSegment { .. } => RSP,
            X86Operation::PopAll { .. } => 0xff,
            X86Operation::Enter { .. } => RSP | RBP,
            X86Operation::Arpl { destination, .. }
            | X86Operation::ReadSegment { destination, .. } => operand(destination),
        },
        Operation::Prefetch { .. }
        | Operation::Cache { .. }
        | Operation::Barrier { .. }
        | Operation::ClearExclusive { .. }
        | Operation::TlsWrite { .. }
        | Operation::X64Jump { .. }
        | Operation::X64LockedUnary { .. }
        | Operation::X64LockedCarry { .. }
        | Operation::X64LockedBinary { .. }
        | Operation::X64DirectionFlag { .. }
        | Operation::X64ZeroUpper { .. }
        | Operation::X64Clflush { .. }
        | Operation::X64Gather { .. }
        | Operation::X64Float16Pack { .. }
        | Operation::VexMemory { .. }
        | Operation::Mmx(_)
        | Operation::X87(_)
        | Operation::Pause
        | Operation::Nop
        | Operation::Exit { .. } => 0,
        _ => u32::MAX,
    }
}
