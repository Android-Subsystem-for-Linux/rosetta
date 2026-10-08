//! A64 解码和编码。这里只处理值,不访问执行内存或线程状态。
#![forbid(unsafe_code)]

pub mod encode;
#[cfg(any(test, feature = "probe"))]
pub mod exposed;
pub mod rename;

use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::SIMDSizeCode;
use yaxpeax_arm::armv8::a64::{InstDecoder, Instruction, Opcode, Operand};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reg(u8);

impl Reg {
    pub const ZERO: Self = Self(31);
    pub const X16: Self = Self(16);
    pub const X17: Self = Self(17);
    pub const LR: Self = Self(30);

    pub const fn new(index: u8) -> Option<Self> {
        if index < 32 { Some(Self(index)) } else { None }
    }

    pub const fn index(self) -> u8 {
        self.0
    }
    pub const fn bits(self) -> u32 {
        self.0 as u32
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    Gpr(Reg),
    Sp,
}

impl Base {
    fn decode(value: u32) -> Self {
        if value == 31 {
            Self::Sp
        } else {
            Self::Gpr(reg(value))
        }
    }
    pub const fn bits(self) -> u32 {
        match self {
            Self::Gpr(r) => r.bits(),
            Self::Sp => 31,
        }
    }
    pub const fn index(self) -> u8 {
        self.bits() as u8
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegSet(u32);

impl RegSet {
    pub fn insert(&mut self, r: Reg) {
        if r != Reg::ZERO {
            self.0 |= 1 << r.index();
        }
    }
    pub const fn contains(self, r: Reg) -> bool {
        self.0 & (1 << r.index()) != 0
    }
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    pub const fn bits(self) -> u32 {
        self.0
    }
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extend {
    Uxtw,
    Lsl,
    Sxtw,
    Sxtx,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offset {
    Immediate(i64),
    Register { reg: Reg, extend: Extend, shift: u8 },
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writeback {
    None,
    Pre(i64),
    Post(i64),
    PostRegister(Reg),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Atomic {
    None,
    LoadExclusive,
    StoreExclusive,
    Ordered,
    ReadModifyWrite,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub base: Base,
    pub offset: Offset,
    pub writeback: Writeback,
    pub bytes: u16,
    pub write: bool,
    pub atomic: Atomic,
    pub normalized: u32,
    pub data_regs: RegSet,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    Direct {
        target: u64,
        link: bool,
    },
    Condition {
        target: u64,
        condition: u8,
    },
    Compare {
        target: u64,
        reg: Reg,
        nonzero: bool,
        wide: bool,
    },
    Test {
        target: u64,
        reg: Reg,
        bit: u8,
        nonzero: bool,
    },
    Indirect {
        reg: Reg,
        link: bool,
        returning: bool,
    },
    Authenticated {
        reg: Reg,
        modifier: Option<Base>,
        key_b: bool,
        link: bool,
        returning: bool,
    },
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Memory(Memory),
    Literal {
        address: u64,
        rt: Reg,
        bytes: u8,
        vector: bool,
        signed: bool,
    },
    PcRelative {
        value: u64,
        rd: Reg,
    },
    Branch(Branch),
    TpidrRead(Reg),
    TpidrReadOnly(Reg),
    TpidrWrite(Reg),
    InvertCarry,
    Syscall,
    InstructionSync,
    Cache {
        reg: Reg,
        operation: CacheOp,
    },
    StackArithmetic,
    ImplicitStack,
    Hint,
    Verbatim,
    Reject(Reject),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOp {
    Zero,
    Clean,
    Invalidate,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    Unallocated,
    Sve,
    Sme,
    Mte,
    Mops,
    System,
    AddressOperation,
    PointerAuthentication,
}

#[derive(Clone, Debug)]
pub struct Decoded {
    pub word: u32,
    pub pc: u64,
    pub action: Action,
    /// 保守触碰集合:分配器必须同时排除读和写,不依赖别名助记符。
    pub touches: RegSet,
    pub touches_sp: bool,
    /// 精确识别的写集合；未知形状保守地视全部触碰值为可能写入。
    pub writes: RegSet,
    pub writes_sp: bool,
    pub vector: bool,
    pub instruction: Option<Instruction>,
}

impl Decoded {
    /// 只吸收无偏移、无写回的 LDR Xn,[Xn]；不改变 SP/原子/向量语义。
    pub fn is_pointer_chase(&self) -> bool {
        self.word & 0xffff_fc00 == 0xf940_0000
            && self.word & 31 == (self.word >> 5) & 31
            && self.word & 31 != 31
            && matches!(self.action, Action::Memory(memory)
                if memory.atomic == Atomic::None && memory.writeback == Writeback::None)
    }
    fn write_effects(&self) -> (RegSet, bool) {
        let mut writes = RegSet::default();
        let mut sp = false;
        let mut destination = |operand: Operand| match operand {
            Operand::Register(_, n) => writes.insert(reg(n as u32)),
            Operand::RegisterOrSP(_, 31) => sp = true,
            Operand::RegisterOrSP(_, n) => writes.insert(reg(n as u32)),
            Operand::RegisterPair(_, n) => {
                writes.insert(reg(n as u32));
                writes.insert(reg(n as u32 + 1));
            }
            _ => {}
        };
        match self.action {
            Action::Branch(branch) => {
                if matches!(
                    branch,
                    Branch::Direct { link: true, .. }
                        | Branch::Indirect { link: true, .. }
                        | Branch::Authenticated { link: true, .. }
                ) {
                    writes.insert(Reg::LR);
                }
            }
            Action::PcRelative { rd, .. } | Action::TpidrRead(rd) | Action::TpidrReadOnly(rd) => {
                writes.insert(rd)
            }
            Action::Literal { rt, vector, .. } => {
                if !vector {
                    writes.insert(rt);
                }
            }
            Action::Hint
            | Action::InvertCarry
            | Action::InstructionSync
            | Action::TpidrWrite(_)
            | Action::Cache { .. } => {}
            Action::Memory(memory) => {
                if memory.atomic == Atomic::ReadModifyWrite {
                    return (self.touches, self.touches_sp);
                }
                if memory.atomic == Atomic::StoreExclusive {
                    destination(self.instruction.as_ref().expect("访存已解码").operands[0]);
                } else if !memory.write {
                    writes = memory.data_regs;
                }
                if memory.writeback != Writeback::None {
                    match memory.base {
                        Base::Gpr(base) => writes.insert(base),
                        Base::Sp => sp = true,
                    }
                }
            }
            Action::Verbatim | Action::StackArithmetic => {
                let instruction = self.instruction.as_ref().expect("直通已解码");
                let word = self.word;
                let integer_destination =
                    matches!(
                        word & 0x1f80_0000,
                        0x1100_0000 | 0x1200_0000 | 0x1280_0000 | 0x1300_0000 | 0x1380_0000
                    ) || matches!(word & 0x1f00_0000, 0x0a00_0000 | 0x0b00_0000 | 0x1b00_0000)
                        || matches!(word & 0x1fe0_0000, 0x1a00_0000 | 0x1a80_0000 | 0x1ac0_0000);
                if instruction.opcode == Opcode::MSR || word & 0x1fe0_0000 == 0x1a40_0000 {
                    // MSR 与条件比较读取 GPR，只写系统状态/NZCV。
                } else if integer_destination || instruction.opcode == Opcode::MRS {
                    destination(instruction.operands[0]);
                } else {
                    return (self.touches, self.touches_sp);
                }
            }
            _ => return (self.touches, self.touches_sp),
        }
        (writes, sp)
    }
}

fn reg(bits: u32) -> Reg {
    Reg((bits & 31) as u8)
}
fn signed(bits: u32, width: u32) -> i64 {
    ((bits as i64) << (64 - width)) >> (64 - width)
}
fn target(pc: u64, imm: u32, bits: u32, shift: u32) -> u64 {
    pc.wrapping_add_signed(signed(imm, bits) << shift)
}

/// yaxpeax-arm 0.5.0 的寄存器形式 MSR 误用四位 Rt。Rt 实际为
/// bits[4:0]；统一修正后，触及分析和重命名前后核对使用同一操作数。
pub(crate) fn normalize_system_register(word: u32, instruction: &mut Instruction) {
    if instruction.opcode == Opcode::MSR && word & 0xfff0_0000 == 0xd510_0000 {
        for operand in &mut instruction.operands {
            if let Operand::Register(size, _) = *operand {
                *operand = Operand::Register(size, (word & 31) as u16);
            }
        }
    }
}

/// 补齐 0.5.0 缺失的 FP16FML vector，并统一 indexed 的操作数。
/// 编码独立核对 LLVM AArch64InstrFormats.td 的
/// SIMDThreeSameVectorFML / SIMDThreeSameVectorFMLIndex 与 NDK oracle。
fn fp16_fml(word: u32) -> Option<Instruction> {
    let vector = match word & 0xbfe0_fc00 {
        0x0e20_ec00 => Some(Opcode::FMLAL),
        0x0ea0_ec00 => Some(Opcode::FMLSL),
        0x2e20_cc00 => Some(Opcode::FMLAL2),
        0x2ea0_cc00 => Some(Opcode::FMLSL2),
        _ => None,
    };
    let (opcode, indexed) = if let Some(opcode) = vector {
        (opcode, false)
    } else {
        (
            match word & 0xbfc0_f400 {
                0x0f80_0000 => Opcode::FMLAL,
                0x0f80_4000 => Opcode::FMLSL,
                0x2f80_8000 => Opcode::FMLAL2,
                0x2f80_c000 => Opcode::FMLSL2,
                _ => return None,
            },
            true,
        )
    };
    let wide = word & (1 << 30) != 0;
    let destination = if wide {
        SIMDSizeCode::Q
    } else {
        SIMDSizeCode::D
    };
    let source = if wide {
        SIMDSizeCode::D
    } else {
        SIMDSizeCode::S
    };
    let third = if indexed {
        let lane = (((word >> 11) & 1) << 2) | (((word >> 21) & 1) << 1) | ((word >> 20) & 1);
        Operand::SIMDRegisterElementsLane(
            SIMDSizeCode::Q,
            ((word >> 16) & 15) as u16,
            SIMDSizeCode::H,
            lane as u8,
        )
    } else {
        Operand::SIMDRegisterElements(source, ((word >> 16) & 31) as u16, SIMDSizeCode::H)
    };
    Some(Instruction {
        opcode,
        operands: [
            Operand::SIMDRegisterElements(destination, (word & 31) as u16, SIMDSizeCode::S),
            Operand::SIMDRegisterElements(source, ((word >> 5) & 31) as u16, SIMDSizeCode::H),
            third,
            Operand::Nothing,
        ],
    })
}

pub(crate) fn decode_raw(word: u32) -> Result<Instruction, yaxpeax_arm::armv8::a64::DecodeError> {
    if let Some(instruction) = fp16_fml(word) {
        return Ok(instruction);
    }
    let mut instruction = InstDecoder::default().decode(&mut U8Reader::new(&word.to_le_bytes()))?;
    normalize_system_register(word, &mut instruction);
    Ok(instruction)
}

pub fn decode(word: u32, pc: u64) -> Decoded {
    let mut result = Decoded {
        word,
        pc,
        action: Action::Reject(Reject::Unallocated),
        touches: RegSet::default(),
        touches_sp: false,
        writes: RegSet::default(),
        writes_sp: false,
        vector: false,
        instruction: None,
    };
    let section = (word >> 25) & 15;
    // FEAT_FLAGM 已在 gVisor 的 guest 契约中。固定的通用解码器
    // 没有 CFINV 操作码;按唯一合法编码识别,它只翻转 NZCV.C。
    if word == 0xd500401f {
        result.action = Action::InvertCarry;
        return result;
    }
    if section == 2 {
        result.action = Action::Reject(Reject::Sve);
        return result;
    }
    if section == 0 && word & 0xffff_0000 != 0 {
        result.action = Action::Reject(Reject::Sme);
        return result;
    }
    let Ok(instruction) = decode_raw(word) else {
        return result;
    };
    if instruction.opcode == Opcode::Invalid || instruction.opcode == Opcode::UDF {
        return result;
    }
    for operand in instruction.operands {
        match operand {
            Operand::Register(_, n) | Operand::RegShift(_, _, _, n) => {
                result.touches.insert(reg(n as u32))
            }
            Operand::RegisterOrSP(_, n) => {
                if n == 31 {
                    result.touches_sp = true;
                } else {
                    result.touches.insert(reg(n as u32));
                }
            }
            Operand::RegisterPair(_, n) => {
                result.touches.insert(reg(n as u32));
                result.touches.insert(reg(n as u32 + 1));
            }
            Operand::RegRegOffset(n, m, _, _, _) | Operand::RegPostIndexReg(n, m) => {
                if n == 31 {
                    result.touches_sp = true;
                } else {
                    result.touches.insert(reg(n as u32));
                }
                result.touches.insert(reg(m as u32));
            }
            Operand::RegPreIndex(n, _, _) | Operand::RegPostIndex(n, _) => {
                if n == 31 {
                    result.touches_sp = true;
                } else {
                    result.touches.insert(reg(n as u32));
                }
            }
            Operand::SIMDRegister(..)
            | Operand::SIMDRegisterElements(..)
            | Operand::SIMDRegisterElementsLane(..)
            | Operand::SIMDRegisterElementsMultipleLane(..)
            | Operand::SIMDRegisterGroup(..)
            | Operand::SIMDRegisterGroupLane(..) => result.vector = true,
            _ => {}
        }
    }
    result.action = classify(word, pc, &instruction, result.touches, result.touches_sp);
    match result.action {
        Action::Branch(
            Branch::Direct { link: true, .. }
            | Branch::Indirect { link: true, .. }
            | Branch::Authenticated { link: true, .. },
        ) => result.touches.insert(Reg::LR),
        Action::ImplicitStack => {
            result.touches.insert(Reg::LR);
            result.touches_sp = true;
        }
        _ => {}
    }
    result.instruction = Some(instruction);
    (result.writes, result.writes_sp) = result.write_effects();
    result
}

fn classify(word: u32, pc: u64, instruction: &Instruction, touches: RegSet, sp: bool) -> Action {
    // Guest ISB 同步的是客体指令流。仅执行宿主 ISB 无法让已翻译的
    // 后继看见其他 executor 对 backing 的写入。
    if instruction.opcode == Opcode::ISB {
        return Action::InstructionSync;
    }
    // 与当前 gVisor AllowedHWCap1/2 保持一致:客体没有 PAuth。
    // HINT 编码在该 CPU 契约下为 NOP;不能借用 executor 的进程密钥,
    // 否则换执行进程后已签名的逻辑返回地址可能无法还原。
    if matches!(
        word,
        0xd503211f
            | 0xd503215f
            | 0xd503219f
            | 0xd50321df
            | 0xd50320ff
            | 0xd503231f
            | 0xd503235f
            | 0xd503239f
            | 0xd50323df
            | 0xd503233f
            | 0xd503237f
            | 0xd50323bf
            | 0xd50323ff
    ) {
        return Action::Hint;
    }
    if matches!(
        instruction.opcode,
        Opcode::PACIA
            | Opcode::PACIB
            | Opcode::PACDA
            | Opcode::PACDB
            | Opcode::AUTIA
            | Opcode::AUTIB
            | Opcode::AUTDA
            | Opcode::AUTDB
            | Opcode::PACIZA
            | Opcode::PACIZB
            | Opcode::PACDZA
            | Opcode::PACDZB
            | Opcode::AUTIZA
            | Opcode::AUTIZB
            | Opcode::AUTDZA
            | Opcode::AUTDZB
            | Opcode::XPACI
            | Opcode::XPACD
            | Opcode::PACGA
            | Opcode::LDRAA
            | Opcode::LDRAB
            | Opcode::BRAA
            | Opcode::BRAAZ
            | Opcode::BRAB
            | Opcode::BRABZ
            | Opcode::BLRAA
            | Opcode::BLRAAZ
            | Opcode::BLRAB
            | Opcode::BLRABZ
            | Opcode::RETAA
            | Opcode::RETAB
    ) {
        return Action::Reject(Reject::PointerAuthentication);
    }
    if word & 0x7c00_0000 == 0x1400_0000 {
        return Action::Branch(Branch::Direct {
            target: target(pc, word & 0x03ff_ffff, 26, 2),
            link: word >> 31 != 0,
        });
    }
    if word & 0xff00_0010 == 0x5400_0000 {
        return Action::Branch(Branch::Condition {
            target: target(pc, (word >> 5) & 0x7ffff, 19, 2),
            condition: (word & 15) as u8,
        });
    }
    if word & 0x7e00_0000 == 0x3400_0000 {
        return Action::Branch(Branch::Compare {
            target: target(pc, (word >> 5) & 0x7ffff, 19, 2),
            reg: reg(word),
            nonzero: word & (1 << 24) != 0,
            wide: word >> 31 != 0,
        });
    }
    if word & 0x7e00_0000 == 0x3600_0000 {
        return Action::Branch(Branch::Test {
            target: target(pc, (word >> 5) & 0x3fff, 14, 2),
            reg: reg(word),
            bit: (((word >> 19) & 31) | ((word >> 26) & 32)) as u8,
            nonzero: word & (1 << 24) != 0,
        });
    }
    if matches!(word & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000) {
        return Action::Branch(Branch::Indirect {
            reg: reg(word >> 5),
            link: word & 0x0020_0000 != 0,
            returning: word & 0x0040_0000 != 0,
        });
    }
    if matches!(
        instruction.opcode,
        Opcode::BRAA
            | Opcode::BRAAZ
            | Opcode::BRAB
            | Opcode::BRABZ
            | Opcode::BLRAA
            | Opcode::BLRAAZ
            | Opcode::BLRAB
            | Opcode::BLRABZ
            | Opcode::RETAA
            | Opcode::RETAB
    ) {
        let returning = matches!(instruction.opcode, Opcode::RETAA | Opcode::RETAB);
        let zero = matches!(
            instruction.opcode,
            Opcode::BRAAZ | Opcode::BRABZ | Opcode::BLRAAZ | Opcode::BLRABZ
        );
        return Action::Branch(Branch::Authenticated {
            reg: if returning { Reg::LR } else { reg(word >> 5) },
            modifier: if returning {
                Some(Base::Sp)
            } else if zero {
                None
            } else {
                Some(Base::decode(word & 31))
            },
            key_b: matches!(
                instruction.opcode,
                Opcode::BRAB | Opcode::BRABZ | Opcode::BLRAB | Opcode::BLRABZ | Opcode::RETAB
            ),
            link: matches!(
                instruction.opcode,
                Opcode::BLRAA | Opcode::BLRAAZ | Opcode::BLRAB | Opcode::BLRABZ
            ),
            returning,
        });
    }
    if word & !0x001f_ffe0 == 0xd400_0001 {
        return Action::Syscall;
    }
    match word & !31 {
        0xd53b_d040 => return Action::TpidrRead(reg(word)),
        0xd53b_d060 => return Action::TpidrReadOnly(reg(word)),
        0xd51b_d040 => return Action::TpidrWrite(reg(word)),
        0xd50b_7420 => {
            return Action::Cache {
                reg: reg(word),
                operation: CacheOp::Zero,
            };
        }
        0xd50b_7b20 | 0xd50b_7a20 | 0xd50b_7e20 | 0xd50b_7c20 => {
            return Action::Cache {
                reg: reg(word),
                operation: CacheOp::Clean,
            };
        }
        0xd50b_7520 => {
            return Action::Cache {
                reg: reg(word),
                operation: CacheOp::Invalidate,
            };
        }
        _ => {}
    }
    if word & 0x1f00_0000 == 0x1000_0000 {
        let imm = ((word >> 5) & 0x7ffff) << 2 | ((word >> 29) & 3);
        let value = if word >> 31 != 0 {
            (pc & !4095).wrapping_add_signed(signed(imm, 21) << 12)
        } else {
            pc.wrapping_add_signed(signed(imm, 21))
        };
        return Action::PcRelative {
            value,
            rd: reg(word),
        };
    }
    if word & 0x3b00_0000 == 0x1800_0000 {
        let vector = word & (1 << 26) != 0;
        let opc = word >> 30;
        if !vector && opc == 3 {
            return Action::Hint;
        }
        return Action::Literal {
            address: target(pc, (word >> 5) & 0x7ffff, 19, 2),
            rt: reg(word),
            bytes: if vector {
                4 << opc
            } else if opc == 1 {
                8
            } else {
                4
            },
            vector,
            signed: !vector && opc == 2,
        };
    }
    if instruction.opcode == Opcode::PRFM {
        return Action::Hint;
    }
    if matches!(
        instruction.opcode,
        Opcode::GMI | Opcode::IRG | Opcode::SUBP | Opcode::SUBPS
    ) {
        return Action::Reject(Reject::Mte);
    }
    if let Some(memory) = memory(word, instruction, touches) {
        // A64 将标量写回基址与数据寄存器重叠列为 constrained
        // unpredictable。不能在重命名后悄悄移除该约束并执行新语义。
        if memory.writeback != Writeback::None
            && matches!(memory.base,
            Base::Gpr(base) if memory.data_regs.contains(base))
        {
            return Action::Reject(Reject::Unallocated);
        }
        return Action::Memory(memory);
    }
    if instruction.operands.iter().any(|o| {
        matches!(
            o,
            Operand::RegPreIndex(..)
                | Operand::RegPostIndex(..)
                | Operand::RegPostIndexReg(..)
                | Operand::RegRegOffset(..)
        )
    }) {
        return Action::Reject(Reject::AddressOperation);
    }
    if matches!(instruction.opcode, Opcode::SYS(_) | Opcode::SYSL(_)) {
        return Action::Reject(Reject::System);
    }
    // PACIASP/PACIBSP/AUTIASP/AUTIBSP 使用隐式 SP,必须单独转换。
    if matches!(word, 0xd503_233f | 0xd503_237f | 0xd503_23bf | 0xd503_23ff) {
        return Action::ImplicitStack;
    }
    // 等待/调度 HINT 采用允许立即完成的语义,不把 dedicated guest
    // 线程停在宿主 WFE/WFI 上。连续 WFE 因而也能及时看到安全点。
    if matches!(
        word,
        0xd503_201f | 0xd503_203f | 0xd503_205f | 0xd503_207f | 0xd503_209f | 0xd503_20bf
    ) || instruction.opcode == Opcode::PRFM
    {
        return Action::Hint;
    }
    if sp {
        return Action::StackArithmetic;
    }
    Action::Verbatim
}

fn memory(word: u32, instruction: &Instruction, _touches: RegSet) -> Option<Memory> {
    let rn = Base::decode((word >> 5) & 31);
    let vector = word & (1 << 26) != 0;
    let opc = (word >> 22) & 3;
    let width = if vector && opc & 2 != 0 {
        16
    } else {
        1u16 << (word >> 30)
    };
    let mut plan = Memory {
        base: rn,
        offset: Offset::Immediate(0),
        writeback: Writeback::None,
        bytes: width,
        write: if vector { opc & 1 == 0 } else { opc == 0 },
        atomic: Atomic::None,
        normalized: word,
        data_regs: data_registers(instruction),
    };
    if word & 0x3b00_0000 == 0x3900_0000 {
        if !vector && opc == 2 && word >> 30 == 3 {
            return None;
        }
        plan.offset = Offset::Immediate(((word >> 10) & 4095) as i64 * width as i64);
        return Some(plan);
    }
    // FEAT_LRCPC2 的 LDAPUR/STLUR 使用独立的 imm9 编码区。
    if word & 0x3f200c00 == 0x19000000 {
        plan.offset = Offset::Immediate(signed((word >> 12) & 511, 9));
        plan.atomic = Atomic::Ordered;
        plan.write = matches!(
            instruction.opcode,
            Opcode::STLUR | Opcode::STLURB | Opcode::STLURH
        );
        return Some(plan);
    }
    if word & 0x3b20_0c00 == 0x3820_0800 {
        let extend = match (word >> 13) & 7 {
            2 => Extend::Uxtw,
            3 => Extend::Lsl,
            6 => Extend::Sxtw,
            7 => Extend::Sxtx,
            _ => return None,
        };
        plan.offset = Offset::Register {
            reg: reg(word >> 16),
            extend,
            shift: if word & (1 << 12) != 0 {
                width.trailing_zeros() as u8
            } else {
                0
            },
        };
        return Some(plan);
    }
    if word & 0x3b20_0000 == 0x3800_0000 {
        let immediate = signed((word >> 12) & 511, 9);
        let mode = (word >> 10) & 3;
        plan.offset = Offset::Immediate(if mode == 1 { 0 } else { immediate });
        plan.writeback = match mode {
            1 => Writeback::Post(immediate),
            3 => Writeback::Pre(immediate),
            _ => Writeback::None,
        };
        if mode == 1 {
            plan.normalized &= !((511 << 12) | (3 << 10));
        }
        if mode == 3 {
            plan.normalized &= !(3 << 10);
        }
        return Some(plan);
    }
    if word & 0x3a00_0000 == 0x2800_0000 {
        let width = if vector {
            4u16 << (word >> 30)
        } else if word >> 30 == 2 {
            8
        } else {
            4
        };
        let immediate = signed((word >> 15) & 127, 7) * width as i64;
        let mode = (word >> 23) & 3;
        plan.bytes = width * 2;
        plan.write = word & (1 << 22) == 0;
        plan.offset = Offset::Immediate(if mode == 1 { 0 } else { immediate });
        plan.writeback = match mode {
            1 => Writeback::Post(immediate),
            3 => Writeback::Pre(immediate),
            _ => Writeback::None,
        };
        if mode == 1 {
            plan.normalized = (word & !((127 << 15) | (3 << 23))) | (2 << 23);
        }
        if mode == 3 {
            plan.normalized = (word & !(3 << 23)) | (2 << 23);
        }
        return Some(plan);
    }
    if word & 0x3f00_0000 == 0x0800_0000 || word & 0x3b20_0c00 == 0x3820_0000 {
        let load = matches!(
            instruction.opcode,
            Opcode::LDXR
                | Opcode::LDXRB
                | Opcode::LDXRH
                | Opcode::LDAXR
                | Opcode::LDAXRB
                | Opcode::LDAXRH
                | Opcode::LDXP
                | Opcode::LDAXP
        );
        let store = matches!(
            instruction.opcode,
            Opcode::STXR
                | Opcode::STXRB
                | Opcode::STXRH
                | Opcode::STLXR
                | Opcode::STLXRB
                | Opcode::STLXRH
                | Opcode::STXP
                | Opcode::STLXP
        );
        let ordered_load = matches!(
            instruction.opcode,
            Opcode::LDAR
                | Opcode::LDARB
                | Opcode::LDARH
                | Opcode::LDLAR
                | Opcode::LDLARB
                | Opcode::LDLARH
                | Opcode::LDAPR
                | Opcode::LDAPRB
                | Opcode::LDAPRH
        );
        let ordered_store = matches!(
            instruction.opcode,
            Opcode::STLR
                | Opcode::STLRB
                | Opcode::STLRH
                | Opcode::STLLR
                | Opcode::STLLRB
                | Opcode::STLLRH
        );
        plan.atomic = if load {
            Atomic::LoadExclusive
        } else if store {
            Atomic::StoreExclusive
        } else if ordered_load || ordered_store {
            Atomic::Ordered
        } else {
            Atomic::ReadModifyWrite
        };
        plan.write = !load && !ordered_load;
        // CASP 的 size 字段表示 32/64 位元素,不是普通访存的 log2(bytes)。
        if instruction
            .operands
            .iter()
            .any(|o| matches!(o, Operand::RegisterPair(..)))
        {
            plan.bytes = 4 << ((word >> 30) & 1);
        }
        if matches!(
            instruction.opcode,
            Opcode::LDXP | Opcode::LDAXP | Opcode::STXP | Opcode::STLXP
        ) || instruction
            .operands
            .iter()
            .any(|o| matches!(o, Operand::RegisterPair(..)))
        {
            plan.bytes *= 2;
        }
        return Some(plan);
    }
    if word & 0x3e00_0000 == 0x0c00_0000 {
        let single = word & (1 << 24) != 0;
        let post = word & (1 << 23) != 0;
        let count = if single {
            (((word >> 13) & 1) << 1) + ((word >> 21) & 1) + 1
        } else {
            match (word >> 12) & 15 {
                0 | 2 => 4,
                4 | 6 => 3,
                7 => 1,
                8 | 10 => 2,
                _ => return None,
            }
        };
        let element = if !single {
            if word & (1 << 30) != 0 { 16 } else { 8 }
        } else {
            match (word >> 14) & 3 {
                0 => 1,
                1 => 2,
                2 => {
                    if word & (1 << 10) != 0 {
                        8
                    } else {
                        4
                    }
                }
                3 => 1 << ((word >> 10) & 3),
                _ => unreachable!(),
            }
        };
        plan.bytes = (count * element) as u16;
        plan.write = word & (1 << 22) == 0;
        if post {
            let rm = reg(word >> 16);
            plan.writeback = if rm == Reg::ZERO {
                Writeback::Post(plan.bytes as i64)
            } else {
                Writeback::PostRegister(rm)
            };
            plan.normalized = word & !((1 << 23) | (31 << 16));
        }
        return Some(plan);
    }
    None
}

fn data_registers(instruction: &Instruction) -> RegSet {
    let mut registers = RegSet::default();
    for operand in instruction.operands {
        match operand {
            Operand::Register(_, n)
            | Operand::RegisterOrSP(_, n)
            | Operand::RegShift(_, _, _, n) => registers.insert(reg(n as u32)),
            Operand::RegisterPair(_, n) => {
                registers.insert(reg(n as u32));
                registers.insert(reg(n as u32 + 1));
            }
            _ => {}
        }
    }
    registers
}

#[cfg(test)]
mod coverage;
