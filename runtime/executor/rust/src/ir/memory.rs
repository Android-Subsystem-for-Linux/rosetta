//! 有效地址、访存宽度与提交语义；不复用整数 ALU 宽度表达向量。

use super::{Register, Tls, Value, Width};

/// 标量原子读改写；判别值对应 A64 LSE 的操作字段。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rmw {
    Add = 0,
    Clear = 1,
    Xor = 2,
    Set = 3,
    SignedMax = 4,
    SignedMin = 5,
    UnsignedMax = 6,
    UnsignedMin = 7,
    Swap = 8,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressWidth {
    Bits16,
    Bits32,
    Bits64,
}

impl AddressWidth {
    pub const fn mask(self) -> u64 {
        match self {
            Self::Bits16 => 0xffff,
            Self::Bits32 => 0xffff_ffff,
            Self::Bits64 => u64::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Address {
    pub base: Value,
    pub index: Option<AddressIndex>,
    pub displacement: i64,
    pub address_width: AddressWidth,
    pub segment: Option<Tls>,
}

impl Address {
    pub(crate) fn constant(self) -> Option<(u64, bool)> {
        let (base, relative) = match self.base {
            Value::Immediate(base) => (base, false),
            Value::GuestPc(base) => (base, true),
            Value::Register(_) => return None,
        };
        if self.index.is_some() || self.segment.is_some() {
            return None;
        }
        let address = base.wrapping_add(self.displacement as u64);
        Some((
            match self.address_width {
                AddressWidth::Bits16 => u64::from(address as u16),
                AddressWidth::Bits32 => u64::from(address as u32),
                AddressWidth::Bits64 => address,
            },
            relative && self.address_width == AddressWidth::Bits64,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Extend {
    Uxtw,
    Lsl,
    Sxtw,
    Sxtx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AddressIndex {
    pub register: Register,
    pub extend: Extend,
    pub shift: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexMode {
    Pre,
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryAddress {
    Offset(Address),
    Indexed {
        base: Register,
        offset: i16,
        mode: IndexMode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoadExtension {
    Zero,
    /// 零扩展到比访存更宽的目标；x64 的目标写入宽度决定是否保留高位。
    ZeroExtend(Width),
    Sign(Width),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ordering {
    /// 普通访存，不附加围栏。x64 普通访存同 Box64 默认 STRONGMEM=0，
    /// 见 docs/subsystems/execution/x64-frontend.md 的内存序一节。
    Plain,
    /// A64 LDAR 家族的 RCsc acquire，不创建独占监视器。
    Acquire,
    /// A64 STLR 家族的 release，不是 store-exclusive。
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SimdWidth {
    Byte,
    Half,
    Word,
    Double,
    Quad,
}

impl SimdWidth {
    pub const fn bytes(self) -> u8 {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
            Self::Double => 8,
            Self::Quad => 16,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SimdRegisters {
    Single(u8),
    Pair(u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryDirection {
    Load,
    Store,
}
