//! x86 家族（主要为 32 位与传统指令）的补充操作描述。
use super::{AddressWidth, Operand, Register, Tls, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X86CarryOp {
    Clear,
    Set,
    Complement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X86BcdOp {
    Daa,
    Das,
    Aaa,
    Aas,
    Aam(u8),
    Aad(u8),
    Salc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X86Operation {
    CarryFlag(X86CarryOp),
    Lahf,
    Sahf,
    /// `LOOP`/`LOOPE`/`LOOPNE`：按 `count_width`（Half/Word/Double）递减 `CX/ECX/RCX`，
    /// 不修改 EFLAGS；`condition` 为 `None`（LOOP）、`Some(true)`（LOOPE）、`Some(false)`（LOOPNE）。
    Loop {
        count_width: Width,
        condition: Option<bool>,
        target: u64,
    },
    PushAll {
        width: Width,
    },
    PopAll {
        width: Width,
    },
    Enter {
        frame_size: u16,
        nesting: u8,
        width: Width,
    },
    Xlat {
        address_width: AddressWidth,
        segment: Option<Tls>,
    },
    Bcd(X86BcdOp),
    Arpl {
        destination: Operand,
        source: Register,
    },
    ReadSegment {
        segment: u8,
        destination: Operand,
        width: Width,
    },
    PushSegment {
        segment: u8,
        width: Width,
    },
    WriteSegment {
        segment: u8,
        source: Operand,
    },
    PopSegment {
        segment: u8,
        width: Width,
    },
}
