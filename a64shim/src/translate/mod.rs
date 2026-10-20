//! 纯翻译层的发射协议。代码、现场回译和链接契约一起产生。
#![forbid(unsafe_code)]

use crate::{
    abi::GuestPc,
    isa::{Base, Reg, RegSet},
};
pub mod block;
mod constants;

/// 单块与发布期直连共用的客体指令无轮询预算。
pub(crate) const MAX_UNPOLLED_INSTRUCTIONS: u32 = 1024;

impl EntryContract {
    pub fn canonical(pin: Option<Base>) -> Self {
        let mut homes = [None; 31];
        for reg in [16, 17, 28] {
            homes[reg] = Some(crate::abi::engine::home(reg as u8));
        }
        let id = pin.map_or(0, |base| base.bits() + 1);
        Self {
            id: ContractId(id),
            pin: pin.map(|logical_base| Pin {
                logical_base,
                native_reg: Reg::X16,
            }),
            poll_anchor: Reg::new(28).expect("锚寄存器"),
            homes,
        }
    }
}

#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash,
)]
pub struct ContractId(pub u32);

/// 钉住值由前驱到后继携带;槽只发布与这一契约匹配的入口。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pin {
    pub logical_base: Base,
    pub native_reg: Reg,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntryContract {
    pub id: ContractId,
    pub pin: Option<Pin>,
    pub poll_anchor: Reg,
    pub homes: [Option<u32>; 31],
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueLocation {
    Hardware(Reg),
    VectorLane {
        vector: u8,
        lane: u8,
    },
    HardwareSp,
    /// 硬件 SP 位于宿主窗口,故障回译时减去该进程的 B。
    MappedSp,
    /// 原生访存基址及其硬件写回值,回译时减去窗口 B。
    Mapped(Reg),
    /// 相对 GuestImage 的字节偏移,不会包含原生线程的地址。
    Image(u32),
    /// 当前原生边界帧的偏移,不是客体逻辑 SP。
    NativeStack(i32),
    Biased {
        reg: Reg,
        delta: i64,
    },
    Constant(u64),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultRecipe {
    pub start: u32,
    pub end: u32,
    pub guest_pc: GuestPc,
    /// 同一发射物内共享的不可变恢复状态,不合并不同 guest PC 的故障点。
    pub state_index: u32,
    pub write: bool,
    pub instruction_fetch: bool,
    /// 无 link 的动态出口保留原 guest 目标寄存器，热命中无需写
    /// requested_pc。取指故障从回译后的 guest 寄存器恢复目标。
    pub fetch_target: Option<Reg>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryState {
    #[serde(
        serialize_with = "RecoveryState::serialize_registers",
        deserialize_with = "RecoveryState::deserialize_registers"
    )]
    pub registers: [ValueLocation; 31],
    pub sp: ValueLocation,
    pub tpidr: ValueLocation,
    /// 临时 Q 寄存器的 guest 原值在引擎私有槽中。
    pub vector_spills: Vec<(u8, u32)>,
}

impl RecoveryState {
    fn serialize_registers<S: serde::Serializer>(
        registers: &[ValueLocation; 31],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let changes: Vec<_> = registers
            .iter()
            .enumerate()
            .filter_map(|(index, location)| {
                let default = ValueLocation::Hardware(Reg::new(index as u8).expect("GPR index"));
                (*location != default).then_some((index as u8, *location))
            })
            .collect();
        serde::Serialize::serialize(&changes, serializer)
    }
    fn deserialize_registers<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[ValueLocation; 31], D::Error> {
        let changes: Vec<(u8, ValueLocation)> = serde::Deserialize::deserialize(deserializer)?;
        if changes.len() > 31 {
            return Err(serde::de::Error::custom("too many register locations"));
        }
        let mut registers = core::array::from_fn(|index| {
            ValueLocation::Hardware(Reg::new(index as u8).expect("GPR index"))
        });
        for (index, location) in changes {
            let Some(slot) = registers.get_mut(index as usize) else {
                return Err(serde::de::Error::custom("invalid register location index"));
            };
            *slot = location;
        }
        Ok(registers)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RuntimeSymbol {
    Dispatch,
    Syscall,
    Safepoint,
    Switch,
    FaultReenter,
    Entry,
    JumpRoot,
    EngineData,
    CacheInvalidate,
    SourceCheck,
    InstructionSync,
    ProfileCounter,
    RegionMissCounter,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Constant {
    Scalar(u64),
    /// 发布期分配的块身份；不把上次进程的身份持久化。
    BlockIdentity,
    /// 发布期分配的可回收采样索引；统计值和进程地址不持久化。
    ProfileIndex,
    GuestRelative(i64),
    /// 引擎地址按语义解析,持久缓存不保存当前进程的指针。
    Runtime(RuntimeSymbol),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelocationKind {
    Const(Constant),
    MapAddress(i64),
    BlockRelative(i64),
    Cancel,
    SlotHigh {
        target: GuestPc,
        contract: ContractId,
    },
    SlotLow {
        target: GuestPc,
        contract: ContractId,
    },
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relocation {
    pub offset: u32,
    pub kind: RelocationKind,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitTarget {
    Direct(GuestPc),
    Indirect(Reg),
    Syscall(GuestPc),
    Fault(GuestPc),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub offset: u32,
    pub target: ExitTarget,
    pub contract: EntryContract,
    /// 链接经过可替换数据槽;源码失效时直连边也重新派发。
    pub polls: bool,
    pub linkable: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeTier {
    Plain,
    Profiling,
    Region,
}

/// An additional, actually read source range. Gaps between ranges are not code.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SourceRange {
    pub pc: GuestPc,
    #[serde(
        serialize_with = "Emission::serialize_words",
        deserialize_with = "Emission::deserialize_words"
    )]
    pub words: Vec<u32>,
    pub hash: u64,
}

impl SourceRange {
    pub fn new(pc: GuestPc, words: Vec<u32>) -> Self {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        Self {
            pc,
            words,
            hash: xxhash_rust::xxh3::xxh3_64(&bytes),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Emission {
    pub guest_pc: GuestPc,
    pub tier: CodeTier,
    /// 区域目标：动态根出口的采样目标，或真实调用证据给出的返回提示。
    pub preferred_target: Option<GuestPc>,
    /// Length of the primary entry's snapshot; other ranges have their own PCs.
    pub source_bytes: u32,
    /// 展开后不经轮询的保守客体指令预算,不等同于源码长度。
    pub instruction_budget: u32,
    pub source_hash: u64,
    /// 原始指令包含跳过的字节；只在局部恢复或可变块入口核对源指纹。
    /// 持久缓存保存可移植发射物，不保存原生指针。
    #[serde(
        serialize_with = "Emission::serialize_words",
        deserialize_with = "Emission::deserialize_words"
    )]
    pub source_words: Vec<u32>,
    pub additional_sources: Vec<SourceRange>,
    #[serde(
        serialize_with = "Emission::serialize_words",
        deserialize_with = "Emission::deserialize_words"
    )]
    pub code: Vec<u32>,
    /// 跳过轮询后仍包含寄存器入口准备的首字节,只供受失效管理的直连。
    pub body_offset: u32,
    /// 必经源码校验后的入口,只由冷路径确认当前块仍有效后续入。
    pub source_check_resume: Option<u32>,
    pub relocations: Vec<Relocation>,
    pub fault_recipes: Vec<FaultRecipe>,
    pub recovery_states: Vec<RecoveryState>,
    pub exits: Vec<Exit>,
    pub entry: EntryContract,
    pub touches: RegSet,
    pub vector_dirty: bool,
    /// Region CFG has a path back to its primary entry. Not used by plain blocks.
    pub root_loop: bool,
}

impl Emission {
    pub fn source_ranges(&self) -> impl Iterator<Item = (GuestPc, &[u32], u64)> {
        std::iter::once((
            self.guest_pc,
            self.source_words.as_slice(),
            self.source_hash,
        ))
        .chain(
            self.additional_sources
                .iter()
                .map(|source| (source.pc, source.words.as_slice(), source.hash)),
        )
    }

    pub fn source_word_count(&self) -> usize {
        self.source_ranges().map(|(_, words, _)| words.len()).sum()
    }

    pub fn source_overlaps(&self, start: GuestPc, length: u64) -> bool {
        if length == 0 {
            return false;
        }
        let start = u128::from(start.0);
        let end = start + u128::from(length);
        self.source_ranges().any(|(pc, words, _)| {
            let pc = u128::from(pc.0);
            pc < end && pc + words.len() as u128 * 4 > start
        })
    }

    fn serialize_words<S: serde::Serializer>(
        words: &[u32],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        serializer.serialize_bytes(&bytes)
    }
    fn deserialize_words<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u32>, D::Error> {
        let bytes: Vec<u8> = serde::Deserialize::deserialize(deserializer)?;
        if !bytes.len().is_multiple_of(4) {
            return Err(serde::de::Error::custom("unaligned instruction bytes"));
        }
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes))
            .collect())
    }
    pub fn rebase(&mut self, pc: GuestPc) {
        let delta = pc.0.wrapping_sub(self.guest_pc.0);
        self.guest_pc = pc;
        if let Some(target) = &mut self.preferred_target {
            target.0 = target.0.wrapping_add(delta);
        }
        for source in &mut self.additional_sources {
            source.pc.0 = source.pc.0.wrapping_add(delta);
        }
        for recipe in &mut self.fault_recipes {
            recipe.guest_pc.0 = recipe.guest_pc.0.wrapping_add(delta);
        }
        for exit in &mut self.exits {
            match &mut exit.target {
                ExitTarget::Direct(target)
                | ExitTarget::Syscall(target)
                | ExitTarget::Fault(target) => target.0 = target.0.wrapping_add(delta),
                ExitTarget::Indirect(_) => {}
            }
        }
        for relocation in &mut self.relocations {
            match &mut relocation.kind {
                RelocationKind::SlotHigh { target, .. }
                | RelocationKind::SlotLow { target, .. } => target.0 = target.0.wrapping_add(delta),
                _ => {}
            }
        }
    }

    /// 发射期完整性核对,与 guest 执行时的地址语义无关。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.root_loop && self.tier != CodeTier::Region {
            return Err("root loop on non-region emission");
        }

        if self.preferred_target.is_some_and(|pc| pc.0 & 3 != 0)
            || (self.tier != CodeTier::Region && self.preferred_target.is_some())
        {
            return Err("区域采样目标无效");
        }

        let bytes = self.code.len().checked_mul(4).ok_or("发射物长度溢出")?;
        if self.source_words.len().checked_mul(4) != Some(self.source_bytes as usize) {
            return Err("源码快照与范围不一致");
        }
        if !self.source_bytes.is_multiple_of(4)
            || (self.instruction_budget as usize) < self.source_word_count()
        {
            return Err("客体指令预算不完整");
        }
        let mut ranges = Vec::new();
        for (pc, words, _) in self.source_ranges() {
            let start = u128::from(pc.0);
            let end = start + words.len() as u128 * 4;
            if pc.0 & 3 != 0 || words.is_empty() || end > 1u128 << 64 {
                return Err("源码范围未对齐、为空或溢出");
            }
            ranges.push((start, end));
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err("源码范围重叠");
        }
        if !self.body_offset.is_multiple_of(4) || self.body_offset as usize >= bytes {
            return Err("块体入口无效");
        }
        if self
            .source_check_resume
            .is_some_and(|offset| offset % 4 != 0 || offset as usize >= bytes)
        {
            return Err("源码校验续入位置无效");
        }
        let mut previous = 0;
        for recipe in &self.fault_recipes {
            if recipe.start < previous || recipe.start >= recipe.end || recipe.end as usize > bytes
            {
                return Err("故障回译区间重叠或超出发射物");
            }
            if recipe
                .fetch_target
                .is_some_and(|reg| !recipe.instruction_fetch || reg.index() >= 32)
            {
                return Err("取指目标寄存器元数据无效");
            }
            if recipe.state_index as usize >= self.recovery_states.len() {
                return Err("故障回译状态索引超出发射物");
            }
            previous = recipe.end;
        }
        let tlb_bytes = core::mem::size_of::<crate::abi::engine::EngineTlb>() as u32;
        for state in &self.recovery_states {
            for location in state.registers.iter().chain([&state.sp, &state.tpidr]) {
                match location {
                    ValueLocation::VectorLane { vector, lane } if *vector >= 32 || *lane >= 2 => {
                        return Err("向量现场槽无效");
                    }
                    ValueLocation::Image(offset)
                        if offset.checked_add(8).is_none_or(|end| end > tlb_bytes) =>
                    {
                        return Err("现场槽超出 EngineTlb");
                    }
                    ValueLocation::Mapped(reg) | ValueLocation::Biased { reg, .. }
                        if reg.index() == 31 =>
                    {
                        return Err("原生 GPR 现场不能使用 ZR/SP 编号");
                    }
                    _ => {}
                }
            }
            let mut seen = 0u32;
            for (vector, offset) in &state.vector_spills {
                if *vector >= 32
                    || seen & (1 << vector) != 0
                    || *offset % 16 != 0
                    || offset.checked_add(16).is_none_or(|end| end > tlb_bytes)
                {
                    return Err("向量原值的回译槽无效或重复");
                }
                seen |= 1 << vector;
            }
        }
        for relocation in &self.relocations {
            if relocation.offset as usize + 8 > bytes || relocation.offset % 8 != 0 {
                return Err("字面量重定位不完整或未对齐");
            }
        }
        for exit in &self.exits {
            if exit.offset as usize >= bytes {
                return Err("出口超出发射物");
            }
        }
        Ok(())
    }
}
