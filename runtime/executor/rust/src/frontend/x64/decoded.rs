//! 将 `yaxpeax_x86::{long_mode, protected_mode}` 归一化为单一解码视图，供 x64 与 x86 共用前端降级。
mod opcode;

pub(super) use opcode::Opcode;

use super::DecodeError;
use crate::{ir::Tls, source::Isa};
use yaxpeax_arch::{Decoder, LengthedInstruction, U8Reader};
use yaxpeax_x86::{long_mode, protected_mode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegClass {
    Q,
    D,
    W,
    B,
    Rb,
    X,
    Y,
    Mm,
    St,
    S,
    Ip,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RegSpec {
    class: RegClass,
    num: u8,
    width: u8,
}

impl RegSpec {
    pub(super) const fn class(self) -> RegClass {
        self.class
    }

    pub(super) const fn num(self) -> u8 {
        self.num
    }

    pub(super) const fn width(self) -> u8 {
        self.width
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DecodedOperand {
    Nothing,
    Register {
        reg: RegSpec,
    },
    ImmediateI8 {
        imm: i8,
    },
    ImmediateU8 {
        imm: u8,
    },
    ImmediateI16 {
        imm: i16,
    },
    ImmediateU16 {
        imm: u16,
    },
    ImmediateI32 {
        imm: i32,
    },
    ImmediateU32 {
        imm: u32,
    },
    ImmediateI64 {
        imm: i64,
    },
    ImmediateU64 {
        imm: u64,
    },
    AbsoluteU16 {
        addr: u16,
    },
    AbsoluteU32 {
        addr: u32,
    },
    AbsoluteU64 {
        addr: u64,
    },
    MemDeref {
        base: RegSpec,
    },
    Disp {
        base: RegSpec,
        disp: i32,
    },
    MemIndexScale {
        index: RegSpec,
        scale: u8,
    },
    MemIndexScaleDisp {
        index: RegSpec,
        scale: u8,
        disp: i32,
    },
    MemBaseIndexScale {
        base: RegSpec,
        index: RegSpec,
        scale: u8,
    },
    MemBaseIndexScaleDisp {
        base: RegSpec,
        index: RegSpec,
        scale: u8,
        disp: i32,
    },
    Other,
}

impl DecodedOperand {
    pub(super) const fn is_memory(self) -> bool {
        matches!(
            self,
            Self::AbsoluteU16 { .. }
                | Self::AbsoluteU32 { .. }
                | Self::AbsoluteU64 { .. }
                | Self::MemDeref { .. }
                | Self::Disp { .. }
                | Self::MemIndexScale { .. }
                | Self::MemIndexScaleDisp { .. }
                | Self::MemBaseIndexScale { .. }
                | Self::MemBaseIndexScaleDisp { .. }
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DecodedPrefixes {
    rep: bool,
    repnz: bool,
    rep_any: bool,
    lock: bool,
    operand_size: bool,
    address_size: bool,
    rex_w: bool,
    vex_l: bool,
    vex_w: bool,
    segment: Option<Tls>,
}

impl DecodedPrefixes {
    pub(super) const fn rep(self) -> bool {
        self.rep
    }
    pub(super) const fn repnz(self) -> bool {
        self.repnz
    }
    pub(super) const fn rep_any(self) -> bool {
        self.rep_any
    }
    pub(super) const fn lock(self) -> bool {
        self.lock
    }
    pub(super) const fn operand_size(self) -> bool {
        self.operand_size
    }
    pub(super) const fn address_size(self) -> bool {
        self.address_size
    }
    pub(super) const fn rex_w(self) -> bool {
        self.rex_w
    }
    pub(super) const fn vex_l(self) -> bool {
        self.vex_l
    }
    pub(super) const fn vex_w(self) -> bool {
        self.vex_w
    }
    pub(super) const fn segment(self) -> Option<Tls> {
        self.segment
    }
}

#[derive(Debug)]
enum RawInstruction {
    Long(long_mode::Instruction),
    Protected(protected_mode::Instruction),
}

pub(super) struct Decoded {
    opcode: Opcode,
    condition: Option<u8>,
    operand_count: u8,
    operands: [DecodedOperand; 4],
    mem_size: Option<u8>,
    pub(super) prefixes: DecodedPrefixes,
    raw: RawInstruction,
}

macro_rules! impl_yaxpeax_mode {
    (
        mod_path = $mode:ident,
        raw_variant = $raw:ident,
        opcode_fn = $opcode_fn:ident,
        decode_fn = $decode_fn:ident,
        rex_w = |$prefixes:ident| $rex_w:expr,
        extra_reg = { $($reg_pat:pat => $reg_res:expr),* $(,)? },
        extra_op = { $($op_pat:pat => $op_res:expr),* $(,)? },
    ) => {
        fn $decode_fn(bytes: &[u8], extra: u8) -> Result<(Decoded, u8), RawError> {
            use $mode::{ConditionCode as C, Operand as O, register_class as rc};

            let inst = $mode::InstDecoder::default()
                .decode(&mut U8Reader::new(bytes))
                .map_err(|error| RawError {
                    too_long: error == $mode::DecodeError::TooLong,
                    exhausted: error == $mode::DecodeError::ExhaustedInput,
                })?;
            let len = inst.len().to_const() as u8 + extra;
            if len > 15 {
                return Err(RawError::INVALID);
            }
            let convert_reg = |reg: $mode::RegSpec| -> RegSpec {
                let class = match reg.class() {
                    $($reg_pat => $reg_res,)*
                    rc::D => RegClass::D,
                    rc::W => RegClass::W,
                    rc::B => RegClass::B,
                    rc::X => RegClass::X,
                    rc::Y => RegClass::Y,
                    rc::MM => RegClass::Mm,
                    rc::ST => RegClass::St,
                    rc::S => RegClass::S,
                    rc::EIP => RegClass::Ip,
                    _ => RegClass::Other,
                };
                RegSpec {
                    class,
                    num: reg.num(),
                    width: reg.width(),
                }
            };
            let convert_op = |op: O| -> DecodedOperand {
                match op {
                    O::Nothing => DecodedOperand::Nothing,
                    O::Register { reg } => DecodedOperand::Register { reg: convert_reg(reg) },
                    O::ImmediateI8 { imm } => DecodedOperand::ImmediateI8 { imm },
                    O::ImmediateU8 { imm } => DecodedOperand::ImmediateU8 { imm },
                    O::ImmediateI16 { imm } => DecodedOperand::ImmediateI16 { imm },
                    O::ImmediateU16 { imm } => DecodedOperand::ImmediateU16 { imm },
                    O::ImmediateI32 { imm } => DecodedOperand::ImmediateI32 { imm },
                    O::ImmediateU32 { imm } => DecodedOperand::ImmediateU32 { imm },
                    O::AbsoluteU32 { addr } => DecodedOperand::AbsoluteU32 { addr },
                    $($op_pat => $op_res,)*
                    O::MemDeref { base } => DecodedOperand::MemDeref { base: convert_reg(base) },
                    O::Disp { base, disp } => DecodedOperand::Disp { base: convert_reg(base), disp },
                    O::MemIndexScale { index, scale } => DecodedOperand::MemIndexScale {
                        index: convert_reg(index),
                        scale,
                    },
                    O::MemIndexScaleDisp { index, scale, disp } => DecodedOperand::MemIndexScaleDisp {
                        index: convert_reg(index),
                        scale,
                        disp,
                    },
                    O::MemBaseIndexScale { base, index, scale } => DecodedOperand::MemBaseIndexScale {
                        base: convert_reg(base),
                        index: convert_reg(index),
                        scale,
                    },
                    O::MemBaseIndexScaleDisp { base, index, scale, disp } => {
                        DecodedOperand::MemBaseIndexScaleDisp {
                            base: convert_reg(base),
                            index: convert_reg(index),
                            scale,
                            disp,
                        }
                    }
                    _ => DecodedOperand::Other,
                }
            };
            let count = inst.operand_count();
            let operands = core::array::from_fn(|i| {
                if (i as u8) < count {
                    convert_op(inst.operand(i as u8))
                } else {
                    DecodedOperand::Nothing
                }
            });
            let $prefixes = &inst.prefixes;
            let segment = match $prefixes.segment() {
                $mode::Segment::FS => Some(Tls::Fs),
                $mode::Segment::GS => Some(Tls::Gs),
                _ => None,
            };
            let condition = inst.opcode().condition().map(|code| match code {
                C::O => 0,
                C::NO => 1,
                C::B => 2,
                C::AE => 3,
                C::Z => 4,
                C::NZ => 5,
                C::BE => 6,
                C::A => 7,
                C::S => 8,
                C::NS => 9,
                C::P => 10,
                C::NP => 11,
                C::L => 12,
                C::GE => 13,
                C::LE => 14,
                C::G => 15,
            });
            Ok((
                Decoded {
                    opcode: Opcode::$opcode_fn(inst.opcode()),
                    condition,
                    operand_count: count,
                    operands,
                    mem_size: inst.mem_size().and_then(|s| s.bytes_size()),
                    prefixes: DecodedPrefixes {
                        rep: $prefixes.rep(),
                        repnz: $prefixes.repnz(),
                        rep_any: $prefixes.rep_any(),
                        lock: $prefixes.lock(),
                        operand_size: $prefixes.operand_size(),
                        address_size: $prefixes.address_size(),
                        rex_w: $rex_w,
                        vex_l: $prefixes.vex().is_some_and(|v| v.l()),
                        vex_w: $prefixes.vex().is_some_and(|v| v.w()),
                        segment,
                    },
                    raw: RawInstruction::$raw(inst),
                },
                len,
            ))
        }
    };
}

impl_yaxpeax_mode!(
    mod_path = long_mode,
    raw_variant = Long,
    opcode_fn = from_long,
    decode_fn = decode_long,
    rex_w = |p| p.rex().is_some_and(|r| r.w()),
    extra_reg = {
        rc::Q => RegClass::Q,
        rc::RB => RegClass::Rb,
        rc::RIP => RegClass::Ip,
    },
    extra_op = {
        O::ImmediateI64 { imm } => DecodedOperand::ImmediateI64 { imm },
        O::ImmediateU64 { imm } => DecodedOperand::ImmediateU64 { imm },
        O::AbsoluteU64 { addr } => DecodedOperand::AbsoluteU64 { addr },
    },
);

impl_yaxpeax_mode!(
    mod_path = protected_mode,
    raw_variant = Protected,
    opcode_fn = from_protected,
    decode_fn = decode_protected,
    rex_w = |_p| false,
    extra_reg = {},
    extra_op = {
        O::AbsoluteU16 { addr } => DecodedOperand::AbsoluteU16 { addr },
    },
);

impl Decoded {
    pub(super) fn decode_raw(isa: Isa, bytes: &[u8], extra: u8) -> Result<(Self, u8), RawError> {
        match isa {
            Isa::X64 => decode_long(bytes, extra),
            Isa::X86 => decode_protected(bytes, extra),
            Isa::A64 => Err(RawError::INVALID),
        }
    }

    pub(super) const fn opcode(&self) -> Opcode {
        self.opcode
    }

    pub(super) const fn condition(&self) -> Option<u8> {
        self.condition
    }

    pub(super) const fn operand_count(&self) -> u8 {
        self.operand_count
    }

    pub(super) fn operand(&self, index: u8) -> DecodedOperand {
        self.operands
            .get(usize::from(index))
            .copied()
            .unwrap_or(DecodedOperand::Nothing)
    }

    pub(super) const fn mem_size(&self) -> Option<u8> {
        self.mem_size
    }

    pub(super) fn unsupported(&self, isa: Isa, pc: u64) -> DecodeError {
        let detail = match &self.raw {
            RawInstruction::Long(inst) => format!("{inst:?}"),
            RawInstruction::Protected(inst) => format!("{inst:?}"),
        };
        DecodeError::Unsupported { isa, pc, detail }
    }
}

pub(super) struct RawError {
    pub(super) too_long: bool,
    pub(super) exhausted: bool,
}

impl RawError {
    const INVALID: Self = Self {
        too_long: false,
        exhausted: false,
    };
}
