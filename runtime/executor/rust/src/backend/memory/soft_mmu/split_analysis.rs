//! Fast/Slow Split 的线性前缀追踪与 IR 访存基址区间提取。

use super::super::{Compiler, structure::decode_structure_info};
use crate::{ir::*, source::Isa};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy)]
pub(super) enum PrefixOrigin {
    /// 源自入口寄存器 `reg` 加上常数字节偏移 `delta`。
    LiveIn { reg: Register, delta: i64 },
    /// 入口前缀中被未知值改写，无法在块首守卫。
    Unknown,
}

/// 单条去优化指令提取出的基址访问范围（最多 2 项，如 `REP MOVS` 含 `RDI` + `RSI`）。
#[derive(Clone, Copy)]
pub(super) struct AccessSpan {
    pub(super) base: Register,
    pub(super) index: Option<AddressIndex>,
    pub(super) addr_width: AddressWidth,
    pub(super) off: i64,
    pub(super) bytes: i32,
}

/// 线性前缀追踪结果：记录每条前缀指令执行**之前**的寄存器来源，以及前缀结束后的来源快照（供循环体使用）。
pub(super) struct PrefixOrigins {
    before_pc: HashMap<u64, HashMap<Register, PrefixOrigin>>,
    after_prefix: HashMap<Register, PrefixOrigin>,
}

impl PrefixOrigins {
    pub(super) fn at(&self, pc: u64, reg: Register) -> Option<PrefixOrigin> {
        self.before_pc
            .get(&pc)
            .unwrap_or(&self.after_prefix)
            .get(&reg)
            .copied()
    }
}

impl Compiler {
    /// 扫描 `entry_pc` 起、首个内部跳转目标或分支前的直线前缀，跟踪 64 位寄存器拷贝与常量偏移。
    pub(super) fn analyze_linear_prefix(
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
    ) -> PrefixOrigins {
        let mut before_pc: HashMap<u64, HashMap<Register, PrefixOrigin>> = HashMap::new();
        let mut origins: HashMap<Register, PrefixOrigin> = HashMap::new();
        let Some(start) = instructions.iter().position(|inst| inst.pc == entry_pc) else {
            return PrefixOrigins {
                before_pc,
                after_prefix: origins,
            };
        };
        let shift_origin =
            |origins: &HashMap<Register, PrefixOrigin>, src: Register, delta: i64| match origins
                .get(&src)
                .copied()
                .unwrap_or(PrefixOrigin::LiveIn { reg: src, delta: 0 })
            {
                PrefixOrigin::LiveIn { reg, delta: prev } => prev
                    .checked_add(delta)
                    .filter(|d| (-2048..=2048).contains(d))
                    .map_or(PrefixOrigin::Unknown, |d| PrefixOrigin::LiveIn {
                        reg,
                        delta: d,
                    }),
                PrefixOrigin::Unknown => PrefixOrigin::Unknown,
            };
        for (offset, inst) in instructions[start..].iter().enumerate() {
            if offset > 0 && targets.contains(&inst.pc) {
                break;
            }
            before_pc.insert(inst.pc, origins.clone());
            match inst.operation {
                Operation::Exit { .. }
                | Operation::X64Jump { .. }
                | Operation::X64Call { .. }
                | Operation::X64Return { .. }
                | Operation::X86(X86Operation::Loop { .. }) => break,
                Operation::Move {
                    destination,
                    source: Value::Register(src),
                    width: Width::Double,
                } => {
                    origins.insert(destination, shift_origin(&origins, src, 0));
                }
                Operation::A64 {
                    word,
                    registers,
                    writes,
                    ..
                } if writes == 1
                    && (word & 0xffe0_ffe0) == 0xaa00_03e0
                    && let (Some(dst), Some(src)) = (registers[0], registers[2]) =>
                {
                    // A64 `MOV Xd, Xm`（`ORR Xd, XZR, Xm`）。
                    origins.insert(dst, shift_origin(&origins, src, 0));
                }
                Operation::A64 {
                    word,
                    registers,
                    writes,
                    ..
                } if writes == 1
                    && (word & 0xbf80_0000) == 0x9100_0000
                    && (word & (1 << 22)) == 0
                    && let (Some(dst), Some(src)) = (registers[0], registers[1]) =>
                {
                    // A64 `ADD/SUB Xd, Xn, #imm12`（不置标志位）。
                    let imm = i64::from((word >> 10) & 0xfff);
                    let delta = if (word & (1 << 30)) != 0 { -imm } else { imm };
                    origins.insert(dst, shift_origin(&origins, src, delta));
                }
                Operation::Address {
                    destination,
                    address,
                    width: Width::Double,
                } if address.index.is_none()
                    && address.segment.is_none()
                    && address.address_width == AddressWidth::Bits64
                    && let Value::Register(src) = address.base =>
                {
                    origins.insert(
                        destination,
                        shift_origin(&origins, src, address.displacement),
                    );
                }
                Operation::Load {
                    destination,
                    address: MemoryAddress::Indexed { base, offset, .. },
                    ..
                } => {
                    let next_base = shift_origin(&origins, base, i64::from(offset));
                    origins.insert(base, next_base);
                    if destination != base {
                        origins.insert(destination, PrefixOrigin::Unknown);
                    }
                }
                Operation::Store {
                    address: MemoryAddress::Indexed { base, offset, .. },
                    ..
                }
                | Operation::StorePair {
                    address: MemoryAddress::Indexed { base, offset, .. },
                    ..
                }
                | Operation::SimdMemory {
                    address: MemoryAddress::Indexed { base, offset, .. },
                    ..
                } => {
                    let next_base = shift_origin(&origins, base, i64::from(offset));
                    origins.insert(base, next_base);
                }
                Operation::LoadPair {
                    destinations,
                    address: MemoryAddress::Indexed { base, offset, .. },
                    ..
                } => {
                    let next_base = shift_origin(&origins, base, i64::from(offset));
                    origins.insert(base, next_base);
                    for dst in destinations {
                        if dst != base {
                            origins.insert(dst, PrefixOrigin::Unknown);
                        }
                    }
                }
                _ => {
                    for dst in Self::op_written_registers(&inst.operation) {
                        origins.insert(dst, PrefixOrigin::Unknown);
                    }
                }
            }
        }
        PrefixOrigins {
            before_pc,
            after_prefix: origins,
        }
    }

    pub(super) fn guardable_register(isa: Isa, reg: Register) -> bool {
        match reg {
            Register::Sp => isa == Isa::A64,
            Register::Gpr(index) => match isa {
                Isa::A64 => index < 31,
                Isa::X64 => index < 16,
                Isa::X86 => index < 8,
            },
            _ => false,
        }
    }

    pub(super) fn extract_access_spans(isa: Isa, op: &Operation) -> Option<Vec<AccessSpan>> {
        let from_addr = |addr: Address, bytes: i32| -> Option<AccessSpan> {
            if addr.segment.is_some() || addr.address_width == AddressWidth::Bits16 {
                return None;
            }
            let Value::Register(base) = addr.base else {
                return None;
            };
            let addr_width = if isa == Isa::X86 {
                AddressWidth::Bits32
            } else {
                addr.address_width
            };
            Some(AccessSpan {
                base,
                index: addr.index,
                addr_width,
                off: addr.displacement,
                bytes,
            })
        };
        let from_mem = |mem: MemoryAddress, bytes: i32| -> Option<AccessSpan> {
            match mem {
                MemoryAddress::Offset(addr) => from_addr(addr, bytes),
                MemoryAddress::Indexed { base, offset, mode } => Some(AccessSpan {
                    base,
                    index: None,
                    addr_width: AddressWidth::Bits64,
                    off: if mode == IndexMode::Pre {
                        i64::from(offset)
                    } else {
                        0
                    },
                    bytes,
                }),
            }
        };
        let from_operand = |operand: Operand, bytes: i32| -> Option<AccessSpan> {
            match operand {
                Operand::Memory(addr) => from_addr(addr, bytes),
                Operand::Value(_) => None,
            }
        };
        match *op {
            Operation::Load { address, width, .. } | Operation::Store { address, width, .. } => {
                Some(vec![from_mem(address, i32::from(width.bits() / 8))?])
            }
            Operation::LoadPair { address, width, .. }
            | Operation::StorePair { address, width, .. } => {
                Some(vec![from_mem(address, i32::from(width.bits() / 8) * 2)?])
            }
            Operation::SimdMemory {
                address,
                registers,
                width,
                ..
            } => {
                let count = match registers {
                    SimdRegisters::Single(_) => 1,
                    SimdRegisters::Pair(_, _) => 2,
                };
                Some(vec![from_mem(address, i32::from(width.bytes()) * count)?])
            }
            Operation::SimdStructure { word, base, .. } => {
                let (_, bytes) = decode_structure_info(word);
                Some(vec![AccessSpan {
                    base,
                    index: None,
                    addr_width: AddressWidth::Bits64,
                    off: 0,
                    bytes: i32::from(bytes),
                }])
            }
            Operation::VexMemory {
                address,
                width,
                wide,
                ..
            } => {
                let bytes = if wide { 32 } else { i32::from(width.bytes()) };
                Some(vec![from_addr(address, bytes)?])
            }
            Operation::X64String {
                kind,
                address_width,
                source_segment,
                width,
                ..
            } => {
                if source_segment.is_some() || address_width == AddressWidth::Bits16 {
                    return None;
                }
                let bytes = i32::from(width.bits() / 8);
                let aw = if isa == Isa::X86 {
                    AddressWidth::Bits32
                } else {
                    address_width
                };
                let mk = |reg| AccessSpan {
                    base: Register::Gpr(reg),
                    index: None,
                    addr_width: aw,
                    off: 0,
                    bytes,
                };
                Some(match kind {
                    StringKind::Store => vec![mk(7)],
                    StringKind::Load => vec![mk(6)],
                    StringKind::Move => vec![mk(7), mk(6)],
                })
            }
            Operation::X64CompareString {
                kind,
                address_width,
                source_segment,
                width,
                ..
            } => {
                if source_segment.is_some() || address_width == AddressWidth::Bits16 {
                    return None;
                }
                let bytes = i32::from(width.bits() / 8);
                let aw = if isa == Isa::X86 {
                    AddressWidth::Bits32
                } else {
                    address_width
                };
                let mk = |reg| AccessSpan {
                    base: Register::Gpr(reg),
                    index: None,
                    addr_width: aw,
                    off: 0,
                    bytes,
                };
                Some(match kind {
                    CompareStringKind::Scan => vec![mk(7)],
                    CompareStringKind::Compare => vec![mk(7), mk(6)],
                })
            }
            Operation::X64StringCompare {
                right: VectorSource::Memory { address, .. },
                ..
            } => Some(vec![from_addr(address, 16)?]),
            Operation::Binary {
                left, right, width, ..
            } => {
                let bytes = i32::from(width.bits() / 8);
                if let Some(span) = from_operand(left, bytes) {
                    Some(vec![span])
                } else {
                    Some(vec![from_operand(right, bytes)?])
                }
            }
            Operation::X64Unary {
                destination, width, ..
            } => Some(vec![from_operand(
                destination,
                i32::from(width.bits() / 8),
            )?]),
            Operation::Prefetch { .. } => Some(Vec::new()),
            _ => None,
        }
    }

    fn op_written_registers(op: &Operation) -> Vec<Register> {
        let mut out = Vec::new();
        match *op {
            Operation::Move { destination, .. }
            | Operation::Extend { destination, .. }
            | Operation::Address { destination, .. }
            | Operation::TlsRead { destination, .. }
            | Operation::Load { destination, .. } => out.push(destination),
            Operation::LoadPair { destinations, .. } => out.extend(destinations),
            Operation::Binary {
                destination: Some(BinaryDestination::Register(dst)),
                ..
            } => out.push(dst),
            Operation::A64 {
                registers, writes, ..
            } => {
                for (i, reg) in registers.into_iter().enumerate() {
                    if (writes & (1 << i)) != 0
                        && let Some(r) = reg
                    {
                        out.push(r);
                    }
                }
            }
            Operation::Store {
                address: MemoryAddress::Indexed { base, .. },
                ..
            }
            | Operation::StorePair {
                address: MemoryAddress::Indexed { base, .. },
                ..
            }
            | Operation::SimdMemory {
                address: MemoryAddress::Indexed { base, .. },
                ..
            }
            | Operation::SimdStructure {
                base,
                advance: Some(_),
                ..
            } => out.push(base),
            _ => {}
        }
        if let Operation::Load {
            address: MemoryAddress::Indexed { base, .. },
            ..
        }
        | Operation::LoadPair {
            address: MemoryAddress::Indexed { base, .. },
            ..
        } = *op
        {
            out.push(base);
        }
        out
    }
}
