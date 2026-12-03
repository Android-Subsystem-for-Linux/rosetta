//! 整数运算种类与 x64 延迟记录编码；宽度仍由共享 Width 表达。
use super::Width;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Binary {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

impl Binary {
    pub const fn evaluate(self, width: Width, left: u64, right: u64) -> u64 {
        let result = match self {
            Self::Add => left.wrapping_add(right),
            Self::Sub => left.wrapping_sub(right),
            Self::And => left & right,
            Self::Or => left | right,
            Self::Xor => left ^ right,
        };
        result & width.mask()
    }

    /// And/Or/Xor 只消费 result 与 tag；left/right 可以保留前序值。
    pub const fn flag_tag(self, width: Width) -> u64 {
        (self as u64 + 1) | ((width as u64) << 3)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShiftKind {
    Left,
    Right,
    Arithmetic,
}

impl ShiftKind {
    pub const fn flag_tag(self, width: Width) -> u64 {
        6 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

/// x64 旋转方向；Carry 形式把旧 CF 作为环的一位。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RotateKind {
    Left,
    Right,
    CarryLeft,
    CarryRight,
}

impl RotateKind {
    /// bit9 是旋转记录；x20 低六位保存有效计数，bit6 保存原始计数是否为一，
    /// bit8..15 保存需要跨延迟记录保留的 PF/AF/ZF/SF（以及 Carry 形式的旧 CF）。
    pub const fn flag_tag(self, width: Width) -> u64 {
        0x200 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CarryBinaryKind {
    Add,
    Subtract,
}

impl CarryBinaryKind {
    /// bit10 是 ADC/SBB 记录；bit5 区分减法，bit6 保存计算时读入的旧 CF。
    pub const fn flag_tag(self, width: Width) -> u64 {
        0x400 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DoubleShiftKind {
    Left,
    Right,
}

impl DoubleShiftKind {
    /// bit11 是 SHLD/SHRD 记录；bit5 区分右移，x20 保存夹取后的有效计数。
    pub const fn flag_tag(self, width: Width) -> u64 {
        0x800 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitTestKind {
    Test,
    Set,
    Reset,
    Complement,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MultiplyKind {
    Unsigned,
    Signed,
}

impl MultiplyKind {
    pub const fn flag_tag(self, width: Width) -> u64 {
        7 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DivideKind {
    Unsigned,
    Signed,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryKind {
    Not,
    Neg,
    Inc,
    Dec,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitCountKind {
    Popcount,
    LeadingZero,
    TrailingZero,
    ScanForward,
    ScanBackward,
}

impl BitCountKind {
    pub const fn flag_tag(self, width: Width) -> u64 {
        0x100 | ((width as u64) << 3) | ((self as u64) << 5)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BmiKind {
    Andn,
    Blsi,
    BlsMask,
    BlsReset,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitPermuteKind {
    Deposit,
    Extract,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShiftXKind {
    Left,
    Right,
    Arithmetic,
    RotateRight,
}

impl BmiKind {
    pub const fn flag_tag(self, width: Width) -> u64 {
        let kind = match self {
            Self::Andn => 5,
            Self::Blsi => 6,
            Self::BlsMask | Self::BlsReset => 7,
        };
        0x100 | ((width as u64) << 3) | (kind << 5)
    }
}
