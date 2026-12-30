//! 128位向量数据操作与标量浮点状态；具体操作声明自身标志效果。
use super::{Address, MemoryDirection, Register, SimdWidth, Width};

mod binary;
mod crypto;
mod hash;
mod multiply;
mod shift;
mod usage;
pub use binary::{VectorBinary, VectorUnary};
pub use crypto::{VectorCryptoBinary, VectorCryptoUnary};
pub use hash::VectorHash;
pub use multiply::VectorMultiply;
pub use shift::{VectorCount, VectorShift};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorSource {
    Register(u8),
    Memory { address: Address, aligned: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorDestination {
    Register(u8),
    Memory(Address),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorPackedConvert {
    DwordsToSingles,
    SinglesToDoubles,
    DwordsToDoubles,
    DoublesToSingles,
    HalfsToSingles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorDuplicate {
    LowDoubles,
    EvenWords,
    OddWords,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorFpUnary {
    SquareRoot(Width),
    ScalarSquareRoot(Width),
    Reciprocal,
    ReciprocalScalar,
    ReciprocalSquareRoot,
    ReciprocalSquareRootScalar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorFmaKind {
    /// `+a * b + c`（VFMADD）
    Add,
    /// `+a * b - c`（VFMSUB）
    Sub,
    /// `-a * b + c`（VFNMADD）
    NegAdd,
    /// `-a * b - c`（VFNMSUB）
    NegSub,
    /// 偶 lane `+a * b - c`，奇 lane `+a * b + c`（VFMADDSUB）
    AddSub,
    /// 偶 lane `+a * b + c`，奇 lane `+a * b - c`（VFMSUBADD）
    SubAdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorFmaOrder {
    /// 132: `a = op1, b = op3, c = op2`
    FirstThirdSecond,
    /// 213: `a = op2, b = op1, c = op3`
    SecondFirstThird,
    /// 231: `a = op2, b = op3, c = op1`
    SecondThirdFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorFpBinary {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    HorizontalAdd,
    HorizontalSub,
    AddSub,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorShuffle {
    Dwords,
    LowWords,
    HighWords,
    Qwords,
    PackedSingles,
    PackedDoubles,
}

impl VectorShuffle {
    pub const fn first(self) -> u8 {
        if matches!(self, Self::HighWords) {
            4
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCompare {
    Unordered,
    Ordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VectorPredicate {
    categories: u8,
    signaling: bool,
}

impl VectorPredicate {
    pub const fn from_control(control: u8) -> Option<Self> {
        if control >= 32 {
            return None;
        }
        let categories = match control & 0x0f {
            0 => 0b0010,
            1 => 0b0001,
            2 => 0b0011,
            3 => 0b1000,
            4 => 0b1101,
            5 => 0b1110,
            6 => 0b1100,
            7 => 0b0111,
            8 => 0b1010,
            9 => 0b1001,
            10 => 0b1011,
            11 => 0,
            12 => 0b0101,
            13 => 0b0110,
            14 => 0b0100,
            _ => 0b1111,
        };
        let signaling = matches!(
            control,
            1 | 2 | 5 | 6 | 9 | 10 | 13 | 14 | 16 | 19 | 20 | 23 | 24 | 27 | 28 | 31
        );
        Some(Self {
            categories,
            signaling,
        })
    }

    pub const fn categories(self) -> u8 {
        self.categories
    }

    pub const fn signaling(self) -> bool {
        self.signaling
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorOp {
    Shift {
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: VectorCount,
    },
    Move {
        destination: u8,
        source: u8,
        width: SimdWidth,
    },
    PackedConvert {
        destination: u8,
        source: VectorSource,
        kind: VectorPackedConvert,
    },
    Duplicate {
        destination: u8,
        source: VectorSource,
        kind: VectorDuplicate,
    },
    Broadcast {
        destination: u8,
        source: VectorSource,
        width: SimdWidth,
    },
    PermuteWithin {
        destination: u8,
        source: u8,
        indices: VectorSource,
        width: Width,
    },
    Permute32 {
        destination: u8,
        indices: u8,
        source: VectorSource,
    },
    Permute64 {
        destination: u8,
        source: VectorSource,
        control: u8,
    },
    Permute128 {
        destination: u8,
        left: u8,
        right: VectorSource,
        control: u8,
    },
    Insert128 {
        destination: u8,
        left: u8,
        right: VectorSource,
        control: u8,
    },
    Extract128 {
        destination: VectorDestination,
        source: u8,
        high: bool,
    },
    ScalarInsert {
        destination: u8,
        left: u8,
        source: u8,
        width: Width,
    },
    /// 标量浮点精度转换；未被结果覆盖的 lane 来自左输入。
    Convert {
        destination: u8,
        left: u8,
        source: VectorSource,
        from: Width,
        to: Width,
    },
    /// 标量浮点到有符号整数；truncate 选择 CVTT，否则使用 MXCSR.RC。
    ToInteger {
        destination: Register,
        source: VectorSource,
        from: Width,
        width: Width,
        truncate: bool,
    },
    ToPackedInteger {
        destination: u8,
        source: VectorSource,
        from: Width,
        truncate: bool,
    },
    FromGeneral {
        destination: u8,
        source: Register,
        width: Width,
    },
    FromInteger {
        destination: u8,
        left: u8,
        source: super::Operand,
        from: Width,
        to: Width,
    },
    InsertGeneral {
        destination: u8,
        left: u8,
        source: super::Operand,
        width: Width,
        lane: u8,
    },
    ToGeneral {
        destination: Register,
        source: u8,
        width: Width,
    },
    ExtractGeneral {
        destination: super::Operand,
        source: u8,
        width: Width,
        lane: u8,
    },
    Mask {
        destination: Register,
        source: u8,
        width: Width,
    },
    Compare {
        kind: VectorCompare,
        left: u8,
        right: VectorSource,
        width: Width,
    },
    /// CMP 的逐 lane 掩码；scalar 时其余 lane 来自左输入。
    Predicate {
        kind: VectorPredicate,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
        scalar: bool,
    },
    /// MINSS/MINSD/MAXSS/MAXSD；NaN 与相等时选择第二操作数。
    MinMax {
        minimum: bool,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
    },
    Shuffle {
        kind: VectorShuffle,
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
    },
    Binary {
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    },
    CryptoBinary {
        kind: VectorCryptoBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    },
    CryptoUnary {
        kind: VectorCryptoUnary,
        destination: u8,
        source: VectorSource,
    },
    Hash {
        kind: VectorHash,
        destination: u8,
        left: u8,
        right: VectorSource,
        third: Option<u8>,
    },
    Unary {
        kind: VectorUnary,
        destination: u8,
        source: VectorSource,
    },
    FpUnary {
        kind: VectorFpUnary,
        destination: u8,
        left: u8,
        source: VectorSource,
    },
    Round {
        destination: u8,
        left: u8,
        source: VectorSource,
        width: Width,
        scalar: bool,
        control: u8,
    },
    /// MOVLHPS/MOVHLPS 的一个 64 位 lane 替换，其它 lane 来自左输入。
    InsertLane {
        destination: u8,
        left: u8,
        source: u8,
        destination_high: bool,
        source_high: bool,
    },
    FpBinary {
        kind: VectorFpBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
        scalar: bool,
    },
    DotProduct {
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
        control: u8,
    },
    InsertFloat {
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
    },
    Fma {
        kind: VectorFmaKind,
        order: VectorFmaOrder,
        destination: u8,
        second: u8,
        third: VectorSource,
        width: Width,
        scalar: bool,
    },
    Select {
        destination: u8,
        left: u8,
        right: VectorSource,
        mask: u8,
        width: Width,
    },
    Widen {
        destination: u8,
        source: VectorSource,
        from: Width,
        to: Width,
        signed: bool,
    },
    Test {
        left: u8,
        right: VectorSource,
        sign_width: Option<Width>,
    },
    MaskMemory {
        direction: MemoryDirection,
        register: u8,
        mask: u8,
        address: Address,
        width: Width,
    },
    PartialMemory {
        direction: super::MemoryDirection,
        register: u8,
        left: u8,
        address: Address,
        high: bool,
    },
}
