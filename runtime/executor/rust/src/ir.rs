//! 两种前端真正共享的操作；A64 普通指令保留编码，不展开成 SSA。
#![forbid(unsafe_code)]

mod control;
mod integer;
mod memory;
mod mmx;
mod string_compare;
mod system;
mod vector;
mod x86;
mod x87;
pub use control::{Condition, ExitKind, InvalidExit};
pub use integer::{
    Binary, BitCountKind, BitPermuteKind, BitTestKind, BmiKind, CarryBinaryKind, DivideKind,
    DoubleShiftKind, MultiplyKind, RotateKind, ShiftKind, ShiftXKind, UnaryKind,
};
pub use memory::{
    Address, AddressIndex, AddressWidth, Extend, IndexMode, LoadExtension, MemoryAddress,
    MemoryDirection, Ordering, Rmw, SimdRegisters, SimdWidth,
};
pub use mmx::MmxOperation;
pub use string_compare::StringCompareResult;
pub use system::{BarrierOp, CacheOp};
pub use vector::{
    VectorBinary, VectorCompare, VectorCount, VectorCryptoBinary, VectorCryptoUnary,
    VectorDestination, VectorDuplicate, VectorFpBinary, VectorFpUnary, VectorHash, VectorMultiply,
    VectorOp, VectorPackedConvert, VectorPredicate, VectorShift, VectorShuffle, VectorSource,
    VectorUnary,
};
pub use x86::{X86BcdOp, X86CarryOp, X86Operation};
pub use x87::{
    X87Binary, X87CompareResult, X87Constant, X87Destination, X87Operation, X87Source,
    X87Transcendental, X87Width,
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    Byte,
    Half,
    Word,
    Double,
}

impl Width {
    pub const fn bits(self) -> u8 {
        match self {
            Self::Byte => 8,
            Self::Half => 16,
            Self::Word => 32,
            Self::Double => 64,
        }
    }

    pub const fn mask(self) -> u64 {
        u64::MAX >> (64 - self.bits())
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Register {
    Gpr(u8),
    /// x64 AH/CH/DH/BH：同号 GPR 的位 8..15。
    HighByte(u8),
    Sp,
    Zero,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Register(Register),
    Immediate(u64),
    GuestPc(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    Value(Value),
    Memory(Address),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryDestination {
    Register(Register),
    /// 写回左侧内存操作数，不重复保存同一有效地址。
    LeftMemory,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tls {
    Tpidr,
    TpidrReadOnly,
    Fs,
    Gs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StringKind {
    Move,
    Store,
    Load,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareStringKind {
    Compare,
    Scan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareRepeat {
    Equal,
    NotEqual,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flags {
    Preserve,
    A64,
    X64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    Mmx(MmxOperation),
    X64StringCompare {
        implicit: bool,
        result: StringCompareResult,
        left: u8,
        right: VectorSource,
        control: u8,
    },
    Vector(VectorOp),
    /// VEX 的 128 位形式清零目的高半部；256 位形式按两个 128 位半部提交。
    Vex {
        operation: VectorOp,
        wide: bool,
    },
    VexMemory {
        direction: MemoryDirection,
        register: u8,
        address: Address,
        width: SimdWidth,
        aligned: bool,
        wide: bool,
    },
    X64ZeroUpper {
        all: bool,
    },
    X87(X87Operation),
    X86(X86Operation),
    X64Push {
        source: Operand,
        width: Width,
    },
    X64Pop {
        destination: Operand,
        width: Width,
    },
    /// PUSHF 必须导出完整 RFLAGS；未物化记录先经冷边界计算。
    X64PushFlags {
        width: Width,
    },
    /// POPF 按用户态权限更新 RFLAGS，并丢弃旧的延迟算术记录。
    X64PopFlags {
        width: Width,
    },
    X64Leave {
        width: Width,
    },
    /// 普通寄存器或内存移位；计数为零时不提交目的或新的延迟标志。
    X64Shift {
        kind: ShiftKind,
        destination: Operand,
        count: Value,
        width: Width,
    },
    /// 普通/通过 CF 的旋转；只延迟提交 CF/OF，PF/AF/ZF/SF 从旧记录捕获。
    X64Rotate {
        kind: RotateKind,
        destination: Operand,
        count: Value,
        width: Width,
    },
    /// ADC/SBB：左右操作数先捕获，旧 CF 同时参与结果和新的延迟标志。
    X64CarryBinary {
        kind: CarryBinaryKind,
        destination: Operand,
        left: Operand,
        right: Operand,
        width: Width,
    },
    /// SHLD/SHRD：源寄存器只提供移入位，目的和标志独立精确提交。
    X64DoubleShift {
        kind: DoubleShiftKind,
        destination: Operand,
        source: Register,
        count: Value,
        width: Width,
    },
    /// MOVS/STOS/LODS；repeat 表示 F3 REP，地址宽度影响计数与指针更新。
    X64String {
        kind: StringKind,
        repeat: bool,
        address_width: AddressWidth,
        source_segment: Option<Tls>,
        width: Width,
    },
    /// CLD/STD 只更新 RFLAGS.DF，不改变已有延迟算术记录。
    X64DirectionFlag {
        set: bool,
    },
    /// CMPS/SCAS；repeat 为 REPE 或 REPNE，按 SUB 语义物化最后一次比较的 RFLAGS。
    X64CompareString {
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        address_width: AddressWidth,
        source_segment: Option<Tls>,
        width: Width,
    },
    /// XADD：内存形式使用原子读改写，源寄存器接收旧目的值。
    X64Xadd {
        destination: Operand,
        source: Register,
        width: Width,
        locked: bool,
    },
    /// BT/BTS/BTR/BTC：只替换 CF；BT 不写目的，其余形式修改寄存器或内存位串。
    X64BitTest {
        kind: BitTestKind,
        destination: Operand,
        offset: Value,
        width: Width,
        locked: bool,
    },
    /// LOCK NOT/NEG/INC/DEC：内存目的的一元原子操作。
    X64LockedUnary {
        kind: UnaryKind,
        address: Address,
        width: Width,
    },
    /// LOCK ADC/SBB：内存目的与旧 CF 共同决定结果和独立延迟 RFLAGS。
    X64LockedCarry {
        kind: CarryBinaryKind,
        address: Address,
        right: Value,
        width: Width,
    },
    /// LOCK ADD/SUB/AND/OR/XOR：只接受内存目的，保留普通 Binary 的 RFLAGS。
    X64LockedBinary {
        kind: Binary,
        address: Address,
        right: Value,
        width: Width,
    },
    /// XCHG：交换目的与源；内存形式无论是否有 F0 都隐含 LOCK。
    X64Xchg {
        destination: Operand,
        source: Register,
        width: Width,
    },
    /// CMPXCHG：隐含比较值为 RAX；内存比较失败也保留目的写周期。
    X64Cmpxchg {
        destination: Operand,
        source: Register,
        width: Width,
        locked: bool,
    },
    /// CMPXCHG8B：比较 EDX:EAX 与 m64，失败零扩展写回，仅替换 ZF。
    X64Cmpxchg8b {
        address: Address,
        locked: bool,
    },
    /// CMPXCHG16B：比较 RDX:RAX 与对齐 m128，失败写回旧值，仅替换 ZF。
    X64Cmpxchg16b {
        address: Address,
        locked: bool,
    },
    /// destination=None 是单操作数隐含 AX/DX:AX 形式；否则只写指定目的。
    /// 两操作数形式把原目的放在 left，三操作数形式把立即数放在 right。
    X64Multiply {
        kind: MultiplyKind,
        destination: Option<Register>,
        left: Operand,
        right: Operand,
        width: Width,
    },
    /// 隐含被除数为 AX、DX:AX、EDX:EAX 或 RDX:RAX；RFLAGS 保持不变。
    X64Divide {
        kind: DivideKind,
        source: Operand,
        width: Width,
    },
    /// CPUID：按运行时 EAX/ECX 返回当前实现的 x64 特性，RFLAGS 不变。
    X64Cpuid,
    /// x64 `PAUSE`（`F3 90`）的自旋提示；架构上是 hint，不改变任何状态。
    Pause,
    /// RDTSC：以同一 CNTVCT_EL0 计数域写入 EDX:EAX，RFLAGS 不变。
    X64Rdtsc,
    /// FXSAVE/FXRSTOR的512字节映像；wide选择64位FIP/FDP格式。
    X64FxState {
        restore: bool,
        wide: bool,
        address: Address,
    },
    /// 标准 XSAVE/XRSTOR 映像及 EDX:EAX 掩码；当前 XCR0 为 x87|SSE。
    X64XState {
        restore: bool,
        wide: bool,
        address: Address,
    },
    X64Xgetbv,
    /// STMXCSR/LDMXCSR 的 32 位 MXCSR 内存读写，不改变 RFLAGS 或 x87 状态。
    X64Mxcsr {
        store: bool,
        address: Address,
    },
    /// x87 控制字或 legacy 环境的读写，不改变 RFLAGS/MXCSR；`size16` 选 0x66 14 字节模式。
    X64FpControl {
        store: bool,
        environment: bool,
        size16: bool,
        address: Address,
    },
    /// FNSTSW 写 AX 或内存中的 x87 状态字。
    X64FpStatus {
        destination: Option<Register>,
        address: Option<Address>,
    },
    /// FINIT 重置 x87 环境而不清空 ST 寄存器或 MXCSR。
    X64FpInit,
    /// 将 RAX 的符号位填满 RDX 的指定位宽；RAX 与 RFLAGS 不变。
    X64SignFill {
        width: Width,
    },
    /// 普通非锁定一元读改写；内存目的保持真实读、写和故障边界。
    X64Unary {
        kind: UnaryKind,
        destination: Operand,
        width: Width,
    },
    X64Byteswap {
        destination: Register,
        width: Width,
    },
    /// MOVBE 的一个操作数必须是内存；RFLAGS 不变。
    X64Movbe {
        destination: Operand,
        source: Operand,
        width: Width,
    },
    X64Crc32 {
        destination: Register,
        source: Operand,
        width: Width,
    },
    X64BitCount {
        kind: BitCountKind,
        destination: Register,
        source: Operand,
        width: Width,
    },
    X64Bmi {
        kind: BmiKind,
        destination: Register,
        first: Option<Register>,
        source: Operand,
        width: Width,
    },
    /// BMI2 的无标志移位；RFLAGS 与旧延迟记录保持不变。
    X64ShiftX {
        kind: ShiftXKind,
        destination: Register,
        source: Operand,
        count: Value,
        width: Width,
    },
    /// MULX：无标志无符号乘法，RDX 为隐含乘数，high/low 分写两个目的。
    X64Mulx {
        high: Register,
        low: Register,
        source: Operand,
        width: Width,
    },
    X64BitPermute {
        kind: BitPermuteKind,
        destination: Register,
        source: Register,
        mask: Operand,
        width: Width,
    },
    /// SETcc 无论条件真假都写入一个字节，保留寄存器目的的高位。
    X64Set {
        condition: u8,
        destination: Operand,
    },
    /// CMOVcc 无条件读源；32 位形式即使条件不成立也清除目的高半，不改变 RFLAGS。
    X64Cmov {
        condition: u8,
        destination: Register,
        source: Operand,
        width: Width,
    },
    /// 完整读取并校验跳转目标，不改变 RSP 或 RFLAGS。
    X64Jump {
        target: Operand,
    },
    /// 先捕获旧操作数的目标，再把完整返回地址压入 guest RSP。
    X64Call {
        target: Operand,
    },
    /// 从 guest RSP 读取目标，并弹出返回地址与无符号立即数字节数。
    X64Return {
        pop_bytes: u16,
    },
    /// 前端确认无访存或控制流，只允许普通数据处理及显式实现的
    /// guest 托管 PSTATE 访问（当前为 DIT）；不能借用其他宿主系统状态。
    /// 寄存器仍由后端核对，托管状态由 Target 对应的执行边界维护。
    A64 {
        word: u32,
        /// 槽位依次对应编码中的 Rd、Rn、Rm、Ra；不是立即数或 SIMD 字段。
        registers: [Option<Register>; 4],
        reads: u8,
        writes: u8,
    },
    Move {
        destination: Register,
        source: Value,
        width: Width,
    },
    Extend {
        destination: Register,
        source: Value,
        from: Width,
        to: Width,
        signed: bool,
    },
    Binary {
        kind: Binary,
        destination: Option<BinaryDestination>,
        left: Operand,
        right: Operand,
        width: Width,
        flags: Flags,
    },
    Address {
        destination: Register,
        address: Address,
        width: Width,
    },
    Load {
        destination: Register,
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
        ordering: Ordering,
    },
    Store {
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    },
    /// 单寄存器 CAS：expected 同时是比较输入和旧内存值的输出；不改变标志位。
    CompareSwap {
        expected: Register,
        desired: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    },
    /// LSE 标量读改写：destination 返回原值，ZR 保留 store 别名语义。
    AtomicRmw {
        kind: Rmw,
        source: Register,
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    },
    /// 原生独占区间的开始；byte/half/word 结果均零扩展到 64 位。
    ExclusiveLoad {
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
    },
    /// 原生独占 pair 区间的开始；仅 Word/Double 宽度，word 结果零扩展到 64 位。
    ExclusiveLoadPair {
        destinations: [Register; 2],
        base: Register,
        width: Width,
        acquire: bool,
    },
    /// status 是 W 寄存器，成功或失败均清零其高 32 位；同步异常不提交结果。
    ExclusiveStore {
        status: Register,
        source: Register,
        base: Register,
        width: Width,
        release: bool,
    },
    /// status 是 W 寄存器，成功或失败均清零其高 32 位；同步异常不提交结果。
    ExclusiveStorePair {
        status: Register,
        sources: [Register; 2],
        base: Register,
        width: Width,
        release: bool,
    },
    ClearExclusive {
        /// CLREX 的 CRm 全部合法，原样保留四位编码。
        option: u8,
    },
    LoadPair {
        destinations: [Register; 2],
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
    },
    StorePair {
        sources: [Register; 2],
        address: MemoryAddress,
        width: Width,
    },
    /// SIMD load 写完整 128 位目标，小宽度访问将高位清零。
    SimdMemory {
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
        /// SSE要求按传输宽度对齐；A64普通SIMD访存没有这一要求。
        aligned: bool,
    },
    /// Advanced SIMD 结构访存：LD1–LD4/ST1–ST4 的多结构、单 lane 与 LDnR。
    /// 保留原编码，后端只替换 Rn/Rm；数据为从 first 起按 32 回绕的 count 个 Q。
    SimdStructure {
        word: u32,
        direction: MemoryDirection,
        base: Register,
        /// 后索引推进量：编码给出的传输字节数，或 Rm。
        advance: Option<Value>,
        first: u8,
        count: u8,
    },
    Prefetch {
        address: Address,
        hint: u8,
    },
    Cache {
        kind: CacheOp,
        /// SYS 的 Xt 为普通 GPR 或 XZR，不含 SP。
        address: Register,
    },
    Barrier {
        kind: BarrierOp,
        option: u8,
    },
    TlsRead {
        destination: Register,
        slot: Tls,
    },
    TlsWrite {
        source: Register,
        slot: Tls,
    },
    Exit {
        kind: ExitKind,
        target: Value,
        condition: Option<Condition>,
    },
    Nop,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Instruction {
    pub pc: u64,
    pub length: u8,
    pub operation: Operation,
}

impl Instruction {
    pub fn next_pc(&self) -> u64 {
        self.pc.wrapping_add(u64::from(self.length))
    }

    pub fn next_pc_for(&self, isa: crate::source::Isa) -> u64 {
        isa.next_pc(self.pc, self.length)
    }
}
