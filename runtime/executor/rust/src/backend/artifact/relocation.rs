//! 随产物重定位的 guest PC 派生常数。

/// 随产物重定位的 guest PC 常数：offset 处是 MOVZ，其后依次是 [`Self::shifts`]
/// 各半字的 MOVK。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestPcRelocation {
    pub offset: u32,
    pub value: u64,
}

impl GuestPcRelocation {
    /// MOVZ 之后由 MOVK 装载的半字位移：始终覆盖低 48 位用户态地址空间（`LSL 16`、`LSL 32`），
    /// 避免 ASLR 落入零半字时少发 `MOVK` 导致其他进程重定位失败与缓存条目失效；仅当高 16 位
    /// 非零时追加 `LSL 48`。
    pub(in crate::backend) fn shifts(value: u64) -> &'static [u32] {
        if value >> 48 != 0 {
            &[16, 32, 48]
        } else {
            &[16, 32]
        }
    }

    /// 序列中每条指令的字节偏移与所装载半字的位移。
    fn words(&self) -> impl Iterator<Item = (usize, u32)> {
        let first = self.offset as usize;
        std::iter::once((first, 0)).chain(
            Self::shifts(self.value)
                .iter()
                .enumerate()
                .map(move |(index, &shift)| (first + 4 * (index + 1), shift)),
        )
    }

    /// 64 位 MOVZ（hw=0）或给定半字的 MOVK，立即数等于 value 对应半字。
    fn matches(word: u32, shift: u32, value: u64) -> bool {
        let opcode = if shift == 0 { 0xd280_0000 } else { 0xf280_0000 };
        word & 0xffe0_0000 == opcode | ((shift / 16) << 21)
            && (word >> 5) & 0xffff == ((value >> shift) & 0xffff) as u32
    }

    pub(super) fn validate(&self, code: &[u8]) -> bool {
        if !self.offset.is_multiple_of(4) {
            return false;
        }
        let mut register = None;
        for (offset, shift) in self.words() {
            let Some(word) = code.get(offset..offset + 4) else {
                return false;
            };
            let word = u32::from_le_bytes(word.try_into().expect("four bytes"));
            if !Self::matches(word, shift, self.value)
                || *register.get_or_insert(word & 31) != word & 31
            {
                return false;
            }
        }
        true
    }

    /// 把序列改写为 pc；新值需要原序列没有的半字时返回 None。
    pub(super) fn patch(&self, code: &mut [u8], pc: u64) -> Option<()> {
        let mut covered = 0xffff_u64;
        for (offset, shift) in self.words() {
            let bytes = code.get_mut(offset..offset + 4)?;
            let word = u32::from_le_bytes(bytes.try_into().ok()?);
            let word = (word & !(0xffff << 5)) | ((((pc >> shift) & 0xffff) as u32) << 5);
            bytes.copy_from_slice(&word.to_le_bytes());
            covered |= 0xffff << shift;
        }
        (pc & !covered == 0).then_some(())
    }
}

/// ARM64 无条件分支 `B imm26` 与带链接调用 `BL imm26` 的操作码。
const BRANCH_OPCODE: u32 = 0x1400_0000;
const CALL_OPCODE: u32 = 0x9400_0000;
const BRANCH_MASK: u32 = 0xfc00_0000;

/// 常数目标出口槽的形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitSlotKind {
    /// 出口原地的 4 字节 ARM64 `B` 指令；产物内初始指向偏移 `vacant` 处的离场桩，
    /// 准入后原地改写为直接跳向目标入口的 `B target`，撤销时改回 `B vacant`。
    Branch { vacant: u32 },
    /// x86/x64 `CALL` 出口原地的 4 字节 ARM64 `BL` 指令；产物内初始指向偏移 `vacant`
    /// 处的离场桩，准入后原地改写为 `BL target`（压入硬件 RSB 并令 `x30` 指向返回垫），
    /// 撤销时改回 `BL vacant`。
    Call { vacant: u32 },
    /// 产物末尾 8 字节对齐数据槽（跨 ISA `ldr x24, =>slot` 读取）；产物内恒为 0，
    /// 准入时写入目标入口地址，未准入时写 0（供跨 ISA 互调路径按 `cbz` 退回查找缓存）。
    Data,
}

/// 常数目标出口槽。产物本身不持运行时指针，重定位只平移 `pc`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitSlot {
    pub offset: u32,
    pub pc: u64,
    pub kind: ExitSlotKind,
    pub isa: crate::source::Isa,
}

impl ExitSlot {
    /// ARM64 `B` 指令有符号 26 位字偏移的可达半径（±128 MiB）；代码区预算不得超过此值。
    pub(crate) const MAX_BRANCH_SPAN: usize = 128 * 1024 * 1024;

    /// 是否为无条件直接分支 `B imm26` 指令字。
    #[inline]
    pub(crate) const fn is_branch_word(word: u32) -> bool {
        word & BRANCH_MASK == BRANCH_OPCODE
    }

    /// 是否为带链接直接调用 `BL imm26` 指令字。
    #[inline]
    pub(crate) const fn is_call_word(word: u32) -> bool {
        word & BRANCH_MASK == CALL_OPCODE
    }

    #[inline]
    fn encode_jump(opcode: u32, site_va: u64, target_va: u64) -> Option<u32> {
        let delta = target_va.wrapping_sub(site_va) as i64;
        let limit = Self::MAX_BRANCH_SPAN as i64;
        if delta & 3 != 0 || !(-limit..limit).contains(&delta) {
            return None;
        }
        Some(opcode | (((delta >> 2) as u32) & 0x03ff_ffff))
    }

    /// 编码从 `site_va` 跳往 `target_va` 的 ARM64 `B` 指令；未按 4 字节对齐或超出 ±128 MiB 返回 `None`。
    #[inline]
    pub(crate) fn encode_branch(site_va: u64, target_va: u64) -> Option<u32> {
        Self::encode_jump(BRANCH_OPCODE, site_va, target_va)
    }

    /// 编码从 `site_va` 调往 `target_va` 的 ARM64 `BL` 指令；未按 4 字节对齐或超出 ±128 MiB 返回 `None`。
    #[inline]
    pub(crate) fn encode_call(site_va: u64, target_va: u64) -> Option<u32> {
        Self::encode_jump(CALL_OPCODE, site_va, target_va)
    }

    /// 若为分支或调用槽，返回离场桩在产物内的字节偏移；数据槽返回 `None`。
    #[inline]
    pub const fn branch_vacant(&self) -> Option<u32> {
        match self.kind {
            ExitSlotKind::Branch { vacant } | ExitSlotKind::Call { vacant } => Some(vacant),
            ExitSlotKind::Data => None,
        }
    }

    pub(super) fn validate(&self, code: &[u8]) -> bool {
        let offset = self.offset as usize;
        match self.kind {
            ExitSlotKind::Branch { vacant } | ExitSlotKind::Call { vacant } => {
                if !self.offset.is_multiple_of(4)
                    || !vacant.is_multiple_of(4)
                    || self.offset == vacant
                    || code.get(vacant as usize..vacant as usize + 4).is_none()
                {
                    return false;
                }
                let Some(bytes) = code.get(offset..offset + 4) else {
                    return false;
                };
                let word = u32::from_le_bytes(bytes.try_into().expect("four bytes"));
                let is_call = matches!(self.kind, ExitSlotKind::Call { .. });
                let expected = if is_call {
                    Self::encode_call(u64::from(self.offset), u64::from(vacant))
                } else {
                    Self::encode_branch(u64::from(self.offset), u64::from(vacant))
                };
                expected.is_some_and(|expected| {
                    (if is_call {
                        Self::is_call_word(word)
                    } else {
                        Self::is_branch_word(word)
                    }) && word == expected
                })
            }
            ExitSlotKind::Data => {
                offset.is_multiple_of(8)
                    && code
                        .get(offset..offset + 8)
                        .is_some_and(|bytes| bytes == [0; 8])
            }
        }
    }
}
