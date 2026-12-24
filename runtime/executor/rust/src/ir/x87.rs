//! x87 寄存器栈、80 位内存格式与常量装载的共享描述。
use super::{Address, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Operation {
    Load {
        source: X87Source,
    },
    Store {
        destination: X87Destination,
        pop: bool,
    },
    StoreInteger {
        address: Address,
        width: Width,
        pop: bool,
        truncate: bool,
    },
    Sign {
        absolute: bool,
    },
    Compare {
        other: X87Source,
        ordered: bool,
        result: X87CompareResult,
        pop: u8,
    },
    Examine,
    ConditionalMove {
        condition: u8,
        source: u8,
    },
    ClearExceptions,
    Free {
        index: u8,
        pop: bool,
    },
    StepTop {
        increment: bool,
    },
    SaveState {
        address: Address,
        size16: bool,
    },
    RestoreState {
        address: Address,
        size16: bool,
    },
    Transcendental(X87Transcendental),
    Binary {
        kind: X87Binary,
        destination: u8,
        source: X87Source,
        pop: bool,
    },
    SquareRoot,
    RoundIntegral,
    Exchange {
        other: u8,
    },
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Transcendental {
    Sin,
    Cos,
    SinCos,
    PartialTan,
    PartialAtan,
    TwoXMinusOne,
    YL2X,
    YL2XP1,
    Scale,
    PartialRemainder,
    PartialRemainderIeee,
    Extract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Binary {
    Add,
    Subtract,
    ReverseSubtract,
    Multiply,
    Divide,
    ReverseDivide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87CompareResult {
    Rflags,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Source {
    Stack(u8),
    Memory { address: Address, width: X87Width },
    IntegerMemory { address: Address, width: Width },
    Constant(X87Constant),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Destination {
    Stack(u8),
    Memory { address: Address, width: X87Width },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Width {
    Single,
    Double,
    Extended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X87Constant {
    One,
    Log2Ten,
    Log2E,
    Pi,
    Log10Two,
    NaturalLogTwo,
    Zero,
}
