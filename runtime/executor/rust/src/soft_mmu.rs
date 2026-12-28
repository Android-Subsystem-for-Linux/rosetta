//! 16 KiB 宿主子页 4 KiB 虚拟化共享 Soft-MMU 契约（PTE 位布局、BRK 编码、跨 4 KiB 描述符与跳板上下文）。
#![forbid(unsafe_code)]
#![cfg_attr(
    not(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    )),
    expect(
        dead_code,
        reason = "PTE flags and cross-trampoline contract items are consumed by aarch64 runtime modules"
    )
)]

use std::collections::BTreeSet;

/// 64-bit 平坦 4 KiB PTE 位定义：高 52 位为有符号相对主窗口页增量 `(host_4k_va - (B + guest_4k_va)) & !0xfff`。
pub const PTE_EFF_R_BIT: u32 = 0;
pub const PTE_EFF_W_BIT: u32 = 1;
pub const PTE_EFF_R: u64 = 1 << PTE_EFF_R_BIT;
pub const PTE_EFF_W: u64 = 1 << PTE_EFF_W_BIT;
pub const PTE_LOGICAL_R: u64 = 1 << 2;
pub const PTE_LOGICAL_W: u64 = 1 << 3;
pub const PTE_LOGICAL_X: u64 = 1 << 4;
pub const PTE_MAPPED: u64 = 1 << 5;
pub const PTE_WATCHED: u64 = 1 << 6;
pub const PTE_DIRECT_WINDOW: u64 = 1 << 7;
pub const PTE_ALIAS_RESIDENT: u64 = 1 << 8;
pub const PTE_TRANSITION: u64 = 1 << 9;
pub const PTE_NON_UNIFORM: u64 = 1 << 10;
pub const PTE_DELTA_MASK: u64 = !0xfff;

/// Soft-MMU 冷退场 `BRK #imm` 编码（仅在 `StatePoint.memory == true && signal == SIGTRAP` 时识别）。
pub const SOFT_MMU_BRK_SLOW_READ: u16 = 0x7000;
/// 含 `DC ZVA`（`ESR.CM = 0, WnR = 1`）。
pub const SOFT_MMU_BRK_SLOW_WRITE: u16 = 0x7001;
pub const SOFT_MMU_BRK_OOB_READ: u16 = 0x7002;
pub const SOFT_MMU_BRK_OOB_WRITE: u16 = 0x7003;
/// `IC IVAU`、`DC CVAU`、`DC CVAC`（`ESR.CM = 1, WnR = 0`）。
pub const SOFT_MMU_BRK_CACHE_READ: u16 = 0x7004;
/// `DC CIVAC`（`ESR.CM = 1, WnR = 1`）。
pub const SOFT_MMU_BRK_CACHE_WRITE: u16 = 0x7005;
/// `shim_soft_mmu_abort` 在 `shim_soft_mmu_window` 捕获待处理 `SIGCHLD` 时的中断退场。
pub const SOFT_MMU_BRK_ABORT: u16 = 0x7007;

/// 单次去优化编译计划：由运行时按热 Mixed 故障集合驱动，后端按此决定局部或整区 Soft-MMU 发射。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoftMmuPlan {
    pub deopt_pcs: BTreeSet<u64>,
    pub allow_fast_slow_split: bool,
    pub allow_sp_cache: bool,
}

/// 后端编译模式：`Direct` 保持 4 KiB 与 Uniform 产物零改动。
#[derive(Clone, Copy, Debug)]
pub enum SoftMmuMode<'a> {
    Direct,
    SingleStep,
    Deopt(&'a SoftMmuPlan),
}

impl SoftMmuMode<'_> {
    pub const fn is_direct(self) -> bool {
        matches!(self, Self::Direct)
    }

    pub const fn is_single_step(self) -> bool {
        matches!(self, Self::SingleStep)
    }

    pub fn deopts_pc(self, pc: u64) -> bool {
        match self {
            Self::Direct => false,
            Self::SingleStep => true,
            Self::Deopt(plan) => plan.deopt_pcs.contains(&pc),
        }
    }
}

/// `shim_soft_mmu_trampoline` 在宿主栈上保存的全寄存器上下文（768 字节，16 字节对齐）。
#[repr(C, align(16))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SoftMmuContext {
    /// 硬件 GPR x0..x30 按原编号直索（16/17/18/27/28 保留槽不承载 guest 状态）。
    pub gpr: [u64; 31],
    /// A64 逻辑 guest SP（`sp - x27`）；x64/x86 为 0。
    pub guest_sp: u64,
    /// 完整 32 个 128 位 SIMD/FP 寄存器 `q0..q31`（A64 与 x64/x86 均全量保存/恢复）。
    pub q: [[u8; 16]; 32],
}

const _: () = {
    assert!(core::mem::size_of::<SoftMmuContext>() == 768);
    assert!(core::mem::align_of::<SoftMmuContext>() == 16);
    assert!(core::mem::offset_of!(SoftMmuContext, gpr) == 0);
    assert!(core::mem::offset_of!(SoftMmuContext, guest_sp) == 248);
    assert!(core::mem::offset_of!(SoftMmuContext, q) == 256);
};

/// 跨 4 KiB 传输结果的 8 位统一物理/架构目标槽编码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetSlot {
    /// 硬件 GPR `0..=30`（普通 GPR 或驻留别名载体），全 64 位写回。
    HwGpr(u8),
    /// `XZR` 丢弃。
    Zero,
    /// 未驻留保留寄存器（`Frame.gpr[n]`，`16|17|18|27|28` 等）。
    FrameGpr(u8),
    /// A64 逻辑 `SP`（`ctx.guest_sp`）。
    Sp,
    /// A64 驻留于 Q 向量 lane 的保留寄存器（`vector: 0..32`, `lane: 0..2`）。
    VectorLane { vector: u8, lane: u8 },
    /// x64/x86 低 8/16 位部分写回 `ctx.gpr[0..16]`，保留高位。
    X64Partial(u8),
    /// x64/x86 高字节 `AH..BH` 写回 `ctx.gpr[0..4]` bits `[15:8]`。
    X64HighByte(u8),
    /// 128 位 SIMD 寄存器 `ctx.q[0..32]`（标量 load 清零高位）。
    SimdQ(u8),
    /// 写回 `Frame.soft_mmu_val[0]`（供 `fx_read` 等中途读回 `x16`）。
    SoftMmuVal0,
    /// 无目标 / 无写回。
    None,
}

impl TargetSlot {
    pub const fn encode(self) -> u8 {
        match self {
            Self::HwGpr(n) => {
                assert!(n < 31);
                n
            }
            Self::Zero => 0x1f,
            Self::FrameGpr(n) => {
                assert!(n < 31);
                0x20 | n
            }
            Self::Sp => 0x3f,
            Self::VectorLane { vector, lane } => {
                assert!(vector < 32 && lane < 2);
                0x40 | (vector << 1) | lane
            }
            Self::X64Partial(n) => {
                assert!(n < 16);
                0x80 | n
            }
            Self::X64HighByte(n) => {
                assert!(n < 4);
                0x90 | n
            }
            Self::SimdQ(q) => {
                assert!(q < 32);
                0xa0 | q
            }
            Self::SoftMmuVal0 => 0xfe,
            Self::None => 0xff,
        }
    }

    pub const fn decode(raw: u8) -> Option<Self> {
        match raw {
            0x00..=0x1e => Some(Self::HwGpr(raw)),
            0x1f => Some(Self::Zero),
            0x20..=0x3e => Some(Self::FrameGpr(raw & 0x1f)),
            0x3f => Some(Self::Sp),
            0x40..=0x7f => Some(Self::VectorLane {
                vector: (raw & 0x3f) >> 1,
                lane: raw & 1,
            }),
            0x80..=0x8f => Some(Self::X64Partial(raw & 0x0f)),
            0x90..=0x93 => Some(Self::X64HighByte(raw & 0x03)),
            0xa0..=0xbf => Some(Self::SimdQ(raw & 0x1f)),
            0xfe => Some(Self::SoftMmuVal0),
            0xff => Some(Self::None),
            _ => None,
        }
    }
}

/// 跨 4 KiB 传输操作类别（bits `[3:0]`）。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftMmuOp {
    GprLoad = 0,
    GprStore = 1,
    GprLoadPair = 2,
    GprStorePair = 3,
    SimdLoad = 4,
    SimdStore = 5,
    SimdLoadPair = 6,
    SimdStorePair = 7,
    SimdStructure = 8,
    X87ExtLoad = 9,
    X87ExtStore = 10,
}

impl SoftMmuOp {
    pub const fn decode(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::GprLoad),
            1 => Some(Self::GprStore),
            2 => Some(Self::GprLoadPair),
            3 => Some(Self::GprStorePair),
            4 => Some(Self::SimdLoad),
            5 => Some(Self::SimdStore),
            6 => Some(Self::SimdLoadPair),
            7 => Some(Self::SimdStorePair),
            8 => Some(Self::SimdStructure),
            9 => Some(Self::X87ExtLoad),
            10 => Some(Self::X87ExtStore),
            _ => None,
        }
    }

    pub const fn is_store(self) -> bool {
        matches!(
            self,
            Self::GprStore
                | Self::GprStorePair
                | Self::SimdStore
                | Self::SimdStorePair
                | Self::X87ExtStore
        )
    }
}

/// 标量 / 成对 GPR 跨 4 KiB 载入的符号/零扩展模式（bits `[8:7]`）。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftMmuExt {
    Zero64 = 0,
    Sign32 = 1,
    Sign64 = 2,
    Zero32 = 3,
}

impl SoftMmuExt {
    pub const fn decode(raw: u8) -> Self {
        match raw & 3 {
            0 => Self::Zero64,
            1 => Self::Sign32,
            2 => Self::Sign64,
            _ => Self::Zero32,
        }
    }
}

/// 嵌入在 `.Lslow_cross` 跳板返回点前 8 字节（`*(ret - 8)`）的 64 位传输描述符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftMmuCrossDesc(pub u64);

/// 普通跨 4 KiB 传输（`op != SimdStructure`）的结构化字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftMmuNormalDesc {
    pub op: SoftMmuOp,
    pub size_log2: u8,
    pub ext: SoftMmuExt,
    pub wb_is_pre: bool,
    pub wb_wrap32: bool,
    pub target0: TargetSlot,
    pub target1: TargetSlot,
    pub wb_target: TargetSlot,
    pub wb_delta: i16,
}

/// `LD1–LD4`/`ST1–ST4`/`LD1R–LD4R` 跨 4 KiB 结构化字段（`op == SimdStructure`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftMmuStructureDesc {
    pub has_writeback: bool,
    pub wb_target: TargetSlot,
    pub total_bytes: u8,
    pub word: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedCrossDesc {
    Normal(SoftMmuNormalDesc),
    Structure(SoftMmuStructureDesc),
}

impl SoftMmuCrossDesc {
    pub const fn encode_normal(desc: SoftMmuNormalDesc) -> Self {
        assert!(!matches!(desc.op, SoftMmuOp::SimdStructure));
        assert!(desc.size_log2 <= 4);
        assert!(desc.wb_delta >= -2048 && desc.wb_delta <= 2047);
        let delta = ((desc.wb_delta as u16) & 0x0fff) as u64;
        let bits = (desc.op as u64)
            | ((desc.size_log2 as u64) << 4)
            | ((desc.ext as u64) << 7)
            | ((desc.wb_is_pre as u64) << 9)
            | ((desc.wb_wrap32 as u64) << 10)
            | ((desc.target0.encode() as u64) << 16)
            | ((desc.target1.encode() as u64) << 24)
            | ((desc.wb_target.encode() as u64) << 32)
            | (delta << 40);
        Self(bits)
    }

    pub const fn encode_structure(desc: SoftMmuStructureDesc) -> Self {
        assert!(desc.total_bytes >= 1 && desc.total_bytes <= 64);
        let bits = (SoftMmuOp::SimdStructure as u64)
            | ((desc.has_writeback as u64) << 4)
            | ((desc.wb_target.encode() as u64) << 8)
            | ((desc.total_bytes as u64) << 16)
            | ((desc.word as u64) << 32);
        Self(bits)
    }

    pub const fn decode(self) -> Option<DecodedCrossDesc> {
        let raw = self.0;
        let Some(op) = SoftMmuOp::decode((raw & 0xf) as u8) else {
            return None;
        };
        if matches!(op, SoftMmuOp::SimdStructure) {
            let has_writeback = (raw & (1 << 4)) != 0;
            let Some(wb_target) = TargetSlot::decode(((raw >> 8) & 0xff) as u8) else {
                return None;
            };
            let total_bytes = ((raw >> 16) & 0xff) as u8;
            if total_bytes == 0 || total_bytes > 64 {
                return None;
            }
            let word = (raw >> 32) as u32;
            return Some(DecodedCrossDesc::Structure(SoftMmuStructureDesc {
                has_writeback,
                wb_target,
                total_bytes,
                word,
            }));
        }
        let size_log2 = ((raw >> 4) & 7) as u8;
        if size_log2 > 4 {
            return None;
        }
        let ext = SoftMmuExt::decode(((raw >> 7) & 3) as u8);
        let wb_is_pre = (raw & (1 << 9)) != 0;
        let wb_wrap32 = (raw & (1 << 10)) != 0;
        let Some(target0) = TargetSlot::decode(((raw >> 16) & 0xff) as u8) else {
            return None;
        };
        let Some(target1) = TargetSlot::decode(((raw >> 24) & 0xff) as u8) else {
            return None;
        };
        let Some(wb_target) = TargetSlot::decode(((raw >> 32) & 0xff) as u8) else {
            return None;
        };
        let delta_raw = ((raw >> 40) & 0x0fff) as i16;
        let wb_delta = (delta_raw << 4) >> 4;
        Some(DecodedCrossDesc::Normal(SoftMmuNormalDesc {
            op,
            size_log2,
            ext,
            wb_is_pre,
            wb_wrap32,
            target0,
            target1,
            wb_target,
            wb_delta,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_slot_round_trips_all_variants() {
        let cases = [
            TargetSlot::HwGpr(0),
            TargetSlot::HwGpr(30),
            TargetSlot::Zero,
            TargetSlot::FrameGpr(16),
            TargetSlot::FrameGpr(28),
            TargetSlot::Sp,
            TargetSlot::VectorLane { vector: 0, lane: 0 },
            TargetSlot::VectorLane {
                vector: 31,
                lane: 1,
            },
            TargetSlot::X64Partial(0),
            TargetSlot::X64Partial(15),
            TargetSlot::X64HighByte(0),
            TargetSlot::X64HighByte(3),
            TargetSlot::SimdQ(0),
            TargetSlot::SimdQ(31),
            TargetSlot::SoftMmuVal0,
            TargetSlot::None,
        ];
        for slot in cases {
            assert_eq!(TargetSlot::decode(slot.encode()), Some(slot));
        }
    }

    #[test]
    fn cross_desc_round_trips_normal_and_structure() {
        let normal = SoftMmuNormalDesc {
            op: SoftMmuOp::SimdLoadPair,
            size_log2: 4,
            ext: SoftMmuExt::Sign64,
            wb_is_pre: true,
            wb_wrap32: true,
            target0: TargetSlot::SimdQ(30),
            target1: TargetSlot::SimdQ(31),
            wb_target: TargetSlot::Sp,
            wb_delta: -1024,
        };
        assert_eq!(
            SoftMmuCrossDesc::encode_normal(normal).decode(),
            Some(DecodedCrossDesc::Normal(normal))
        );

        let structure = SoftMmuStructureDesc {
            has_writeback: true,
            wb_target: TargetSlot::FrameGpr(18),
            total_bytes: 64,
            word: 0x4cdf_225e,
        };
        assert_eq!(
            SoftMmuCrossDesc::encode_structure(structure).decode(),
            Some(DecodedCrossDesc::Structure(structure))
        );
    }
}
