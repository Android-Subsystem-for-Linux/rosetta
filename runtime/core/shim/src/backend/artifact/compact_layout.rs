//! 位置无关的紧凑恢复布局：全部 guest PC 转为相对入口的 `i64` 偏移。
#![forbid(unsafe_code)]

use crate::{
    ir::{Binary, CarryBinaryKind, Flags, Register, Tls, Value, VectorShift, Width},
    recovery::{
        BinaryCompletion, Binding, Layout, Location, MmxCompletion, RecoveryError,
        VectorCompletion, X64AtomicCompletion, X64AtomicKind, X64AtomicOutcome, X64FlagsResult,
    },
};

pub(super) fn encode_pc(entry: u64, pc: u64) -> i64 {
    pc.wrapping_sub(entry) as i64
}

pub(super) fn decode_pc(entry: u64, delta: i64) -> Result<u64, RecoveryError> {
    entry
        .checked_add_signed(delta)
        .ok_or(RecoveryError::Encoding)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) enum CompactLocation {
    Hardware(u8),
    GuestAddress(u8),
    Displaced {
        hardware: u8,
        delta: i64,
    },
    VectorLane {
        vector: u8,
        lane: u8,
    },
    Partial {
        hardware: u8,
        original: u8,
        shift: u8,
        width: Width,
    },
    X64Conditional {
        predicate: u8,
        value: u8,
        original: u8,
        width: Width,
    },
    Frame(Register),
    GuestPc(i64),
    Constant(u64),
}

impl CompactLocation {
    fn encode(entry: u64, location: Location) -> Self {
        match location {
            Location::Hardware(r) => Self::Hardware(r),
            Location::GuestAddress(r) => Self::GuestAddress(r),
            Location::Displaced { hardware, delta } => Self::Displaced { hardware, delta },
            Location::VectorLane { vector, lane } => Self::VectorLane { vector, lane },
            Location::Partial {
                hardware,
                original,
                shift,
                width,
            } => Self::Partial {
                hardware,
                original,
                shift,
                width,
            },
            Location::X64Conditional {
                predicate,
                value,
                original,
                width,
            } => Self::X64Conditional {
                predicate,
                value,
                original,
                width,
            },
            Location::Frame(r) => Self::Frame(r),
            Location::GuestPc(pc) => Self::GuestPc(encode_pc(entry, pc)),
            Location::Constant(value) => Self::Constant(value),
        }
    }

    fn decode(self, entry: u64) -> Result<Location, RecoveryError> {
        Ok(match self {
            Self::Hardware(r) => Location::Hardware(r),
            Self::GuestAddress(r) => Location::GuestAddress(r),
            Self::Displaced { hardware, delta } => Location::Displaced { hardware, delta },
            Self::VectorLane { vector, lane } => Location::VectorLane { vector, lane },
            Self::Partial {
                hardware,
                original,
                shift,
                width,
            } => Location::Partial {
                hardware,
                original,
                shift,
                width,
            },
            Self::X64Conditional {
                predicate,
                value,
                original,
                width,
            } => Location::X64Conditional {
                predicate,
                value,
                original,
                width,
            },
            Self::Frame(r) => Location::Frame(r),
            Self::GuestPc(delta) => Location::GuestPc(decode_pc(entry, delta)?),
            Self::Constant(value) => Location::Constant(value),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum CompactValue {
    Register(Register),
    Immediate(u64),
    GuestPc(i64),
}

impl CompactValue {
    fn encode(entry: u64, value: Value) -> Self {
        match value {
            Value::Register(r) => Self::Register(r),
            Value::Immediate(v) => Self::Immediate(v),
            Value::GuestPc(pc) => Self::GuestPc(encode_pc(entry, pc)),
        }
    }

    fn decode(self, entry: u64) -> Result<Value, RecoveryError> {
        Ok(match self {
            Self::Register(r) => Value::Register(r),
            Self::Immediate(v) => Value::Immediate(v),
            Self::GuestPc(delta) => Value::GuestPc(decode_pc(entry, delta)?),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactBinaryCompletion {
    kind: Binary,
    destination: Option<Register>,
    left: CompactLocation,
    right: CompactLocation,
    width: Width,
    flags: Flags,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactX64FlagsResult {
    kind: Binary,
    width: Width,
    result: CompactLocation,
    right: CompactLocation,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum CompactVectorCompletion {
    /// 不含 `Location` 的纯向量完成变体；编解码均按全量枚举显式核对。
    Plain(VectorCompletion),
    Shift {
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: CompactLocation,
    },
    ScalarResult {
        destination: u8,
        left: u8,
        source: u8,
        width: Width,
        invalid: CompactLocation,
    },
    ToInteger {
        destination: Register,
        value: CompactLocation,
        status: CompactLocation,
        width: Width,
    },
    InsertGeneral {
        destination: u8,
        left: u8,
        value: CompactLocation,
        width: Width,
        lane: u8,
    },
    FpResult {
        destination: u8,
        source: u8,
        status: CompactLocation,
    },
}

impl CompactVectorCompletion {
    fn is_plain(vector: &VectorCompletion) -> bool {
        match vector {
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
            | VectorCompletion::Test { .. } => true,
            VectorCompletion::Shift { .. }
            | VectorCompletion::ScalarResult { .. }
            | VectorCompletion::ToInteger { .. }
            | VectorCompletion::InsertGeneral { .. }
            | VectorCompletion::FpResult { .. } => false,
        }
    }

    fn encode(entry: u64, vector: VectorCompletion) -> Self {
        match vector {
            VectorCompletion::Shift {
                kind,
                destination,
                left,
                count,
            } => Self::Shift {
                kind,
                destination,
                left,
                count: CompactLocation::encode(entry, count),
            },
            VectorCompletion::ScalarResult {
                destination,
                left,
                source,
                width,
                invalid,
            } => Self::ScalarResult {
                destination,
                left,
                source,
                width,
                invalid: CompactLocation::encode(entry, invalid),
            },
            VectorCompletion::ToInteger {
                destination,
                value,
                status,
                width,
            } => Self::ToInteger {
                destination,
                value: CompactLocation::encode(entry, value),
                status: CompactLocation::encode(entry, status),
                width,
            },
            VectorCompletion::InsertGeneral {
                destination,
                left,
                value,
                width,
                lane,
            } => Self::InsertGeneral {
                destination,
                left,
                value: CompactLocation::encode(entry, value),
                width,
                lane,
            },
            VectorCompletion::FpResult {
                destination,
                source,
                status,
            } => Self::FpResult {
                destination,
                source,
                status: CompactLocation::encode(entry, status),
            },
            plain => {
                debug_assert!(Self::is_plain(&plain));
                Self::Plain(plain)
            }
        }
    }

    fn decode(self, entry: u64) -> Result<VectorCompletion, RecoveryError> {
        Ok(match self {
            Self::Plain(vector) if Self::is_plain(&vector) => vector,
            Self::Plain(_) => return Err(RecoveryError::Encoding),
            Self::Shift {
                kind,
                destination,
                left,
                count,
            } => VectorCompletion::Shift {
                kind,
                destination,
                left,
                count: count.decode(entry)?,
            },
            Self::ScalarResult {
                destination,
                left,
                source,
                width,
                invalid,
            } => VectorCompletion::ScalarResult {
                destination,
                left,
                source,
                width,
                invalid: invalid.decode(entry)?,
            },
            Self::ToInteger {
                destination,
                value,
                status,
                width,
            } => VectorCompletion::ToInteger {
                destination,
                value: value.decode(entry)?,
                status: status.decode(entry)?,
                width,
            },
            Self::InsertGeneral {
                destination,
                left,
                value,
                width,
                lane,
            } => VectorCompletion::InsertGeneral {
                destination,
                left,
                value: value.decode(entry)?,
                width,
                lane,
            },
            Self::FpResult {
                destination,
                source,
                status,
            } => VectorCompletion::FpResult {
                destination,
                source,
                status: status.decode(entry)?,
            },
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum CompactX64AtomicKind {
    /// 不含 `Value` 的纯原子完成变体；编解码均按全量枚举显式核对。
    Plain(X64AtomicKind),
    Binary {
        kind: Binary,
        right: CompactValue,
        old: u8,
    },
    Carry {
        kind: CarryBinaryKind,
        right: CompactValue,
        old: u8,
    },
}

impl CompactX64AtomicKind {
    fn is_plain(kind: &X64AtomicKind) -> bool {
        match kind {
            X64AtomicKind::Xadd { .. }
            | X64AtomicKind::Cmpxchg { .. }
            | X64AtomicKind::Xchg { .. }
            | X64AtomicKind::Unary { .. }
            | X64AtomicKind::BitTest { .. }
            | X64AtomicKind::Cmpxchg8b { .. }
            | X64AtomicKind::Cmpxchg16b { .. } => true,
            X64AtomicKind::Binary { .. } | X64AtomicKind::Carry { .. } => false,
        }
    }

    fn encode(entry: u64, kind: X64AtomicKind) -> Self {
        match kind {
            X64AtomicKind::Binary { kind, right, old } => Self::Binary {
                kind,
                right: CompactValue::encode(entry, right),
                old,
            },
            X64AtomicKind::Carry { kind, right, old } => Self::Carry {
                kind,
                right: CompactValue::encode(entry, right),
                old,
            },
            plain => {
                debug_assert!(Self::is_plain(&plain));
                Self::Plain(plain)
            }
        }
    }

    fn decode(self, entry: u64) -> Result<X64AtomicKind, RecoveryError> {
        Ok(match self {
            Self::Plain(kind) if Self::is_plain(&kind) => kind,
            Self::Plain(_) => return Err(RecoveryError::Encoding),
            Self::Binary { kind, right, old } => X64AtomicKind::Binary {
                kind,
                right: right.decode(entry)?,
                old,
            },
            Self::Carry { kind, right, old } => X64AtomicKind::Carry {
                kind,
                right: right.decode(entry)?,
                old,
            },
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactX64AtomicCompletion {
    pc: i64,
    next_pc: i64,
    kind: CompactX64AtomicKind,
    outcome: X64AtomicOutcome,
    width: Width,
}

impl CompactX64AtomicCompletion {
    fn encode(entry: u64, atomic: X64AtomicCompletion) -> Self {
        let X64AtomicCompletion {
            pc,
            next_pc,
            kind,
            outcome,
            width,
        } = atomic;
        Self {
            pc: encode_pc(entry, pc),
            next_pc: encode_pc(entry, next_pc),
            kind: CompactX64AtomicKind::encode(entry, kind),
            outcome,
            width,
        }
    }

    fn decode(self, entry: u64) -> Result<X64AtomicCompletion, RecoveryError> {
        Ok(X64AtomicCompletion {
            pc: decode_pc(entry, self.pc)?,
            next_pc: decode_pc(entry, self.next_pc)?,
            kind: self.kind.decode(entry)?,
            outcome: self.outcome,
            width: self.width,
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CompactLayout {
    bindings: Vec<(Register, CompactLocation)>,
    tls: Vec<(Tls, CompactLocation)>,
    saved_vectors: u32,
    complete_binary: Option<Box<CompactBinaryCompletion>>,
    complete_vector: Option<Box<CompactVectorCompletion>>,
    complete_mmx: Option<MmxCompletion>,
    complete_atomic: Option<Box<CompactX64AtomicCompletion>>,
    fpcr: Option<CompactLocation>,
    fpsr: Option<CompactLocation>,
    preserve_deferred: bool,
    fault_flags: Option<u8>,
    x64_flags: Option<Box<CompactX64FlagsResult>>,
}

impl CompactLayout {
    pub(super) fn encode(entry: u64, layout: &Layout) -> Self {
        let Layout {
            bindings,
            tls,
            saved_vectors,
            complete_binary,
            complete_vector,
            complete_mmx,
            complete_atomic,
            fpcr,
            fpsr,
            preserve_deferred,
            fault_flags,
            x64_flags,
        } = layout;
        Self {
            bindings: bindings
                .iter()
                .map(|b| (b.register, CompactLocation::encode(entry, b.location)))
                .collect(),
            tls: tls
                .iter()
                .map(|&(slot, loc)| (slot, CompactLocation::encode(entry, loc)))
                .collect(),
            saved_vectors: *saved_vectors,
            complete_binary: complete_binary.as_deref().map(|b| {
                Box::new(CompactBinaryCompletion {
                    kind: b.kind,
                    destination: b.destination,
                    left: CompactLocation::encode(entry, b.left),
                    right: CompactLocation::encode(entry, b.right),
                    width: b.width,
                    flags: b.flags,
                })
            }),
            complete_vector: complete_vector
                .as_deref()
                .map(|&v| Box::new(CompactVectorCompletion::encode(entry, v))),
            complete_mmx: *complete_mmx,
            complete_atomic: complete_atomic
                .as_deref()
                .map(|&a| Box::new(CompactX64AtomicCompletion::encode(entry, a))),
            fpcr: fpcr.map(|loc| CompactLocation::encode(entry, loc)),
            fpsr: fpsr.map(|loc| CompactLocation::encode(entry, loc)),
            preserve_deferred: *preserve_deferred,
            fault_flags: *fault_flags,
            x64_flags: x64_flags.as_deref().map(|f| {
                Box::new(CompactX64FlagsResult {
                    kind: f.kind,
                    width: f.width,
                    result: CompactLocation::encode(entry, f.result),
                    right: CompactLocation::encode(entry, f.right),
                })
            }),
        }
    }

    pub(super) fn decode(self, entry: u64) -> Result<Layout, RecoveryError> {
        let bindings = self
            .bindings
            .into_iter()
            .map(|(register, location)| {
                Ok(Binding {
                    register,
                    location: location.decode(entry)?,
                })
            })
            .collect::<Result<Vec<_>, RecoveryError>>()?;
        let tls = self
            .tls
            .into_iter()
            .map(|(slot, location)| Ok((slot, location.decode(entry)?)))
            .collect::<Result<Vec<_>, RecoveryError>>()?;
        let complete_binary = self
            .complete_binary
            .map(|b| {
                Ok(Box::new(BinaryCompletion {
                    kind: b.kind,
                    destination: b.destination,
                    left: b.left.decode(entry)?,
                    right: b.right.decode(entry)?,
                    width: b.width,
                    flags: b.flags,
                }))
            })
            .transpose()?;
        let complete_vector = self
            .complete_vector
            .map(|v| Ok(Box::new(v.decode(entry)?)))
            .transpose()?;
        let complete_atomic = self
            .complete_atomic
            .map(|a| Ok(Box::new(a.decode(entry)?)))
            .transpose()?;
        let x64_flags = self
            .x64_flags
            .map(|f| {
                Ok(Box::new(X64FlagsResult {
                    kind: f.kind,
                    width: f.width,
                    result: f.result.decode(entry)?,
                    right: f.right.decode(entry)?,
                }))
            })
            .transpose()?;
        Ok(Layout {
            bindings,
            tls,
            saved_vectors: self.saved_vectors,
            complete_binary,
            complete_vector,
            complete_mmx: self.complete_mmx,
            complete_atomic,
            fpcr: self.fpcr.map(|loc| loc.decode(entry)).transpose()?,
            fpsr: self.fpsr.map(|loc| loc.decode(entry)).transpose()?,
            preserve_deferred: self.preserve_deferred,
            fault_flags: self.fault_flags,
            x64_flags,
        })
    }
}
