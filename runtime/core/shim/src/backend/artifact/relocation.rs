//! 随产物重定位的 guest PC 派生常数。

/// 随产物重定位的 guest PC 常数：offset 处是 MOVZ，其后依次是 [`Self::shifts`]
/// 各半字的 MOVK。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestPcRelocation {
    pub offset: u32,
    pub value: u64,
}

impl GuestPcRelocation {
    /// MOVZ 之后由 MOVK 装载的半字位移：只装非零半字，重定位后需要新半字时放弃。
    pub(in crate::backend) fn shifts(value: u64) -> impl Iterator<Item = u32> {
        [16, 32, 48]
            .into_iter()
            .filter(move |&shift| (value >> shift) & 0xffff != 0)
    }

    /// 序列中每条指令的字节偏移与所装载半字的位移。
    fn words(&self) -> impl Iterator<Item = (usize, u32)> {
        let first = self.offset as usize;
        std::iter::once((first, 0)).chain(
            Self::shifts(self.value)
                .enumerate()
                .map(move |(index, shift)| (first + 4 * (index + 1), shift)),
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

/// 常数目标出口槽：offset 处 8 字节在产物里恒为 0。发布进代码区后，槽值是 pc 在
/// `isa` 跳转表中的入口，未准入时按 `vacant` 写入产物内离场桩地址（`None` 时写 0，
/// 供跨 ISA 互调路径按 `cbz` 退回查找缓存），由代码区随准入与撤销写入。产物本身不持
/// 运行时指针，重定位只平移 pc。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitSlot {
    pub offset: u32,
    pub pc: u64,
    pub vacant: Option<u32>,
    pub isa: crate::source::Isa,
}

impl ExitSlot {
    pub(super) fn validate(&self, code: &[u8]) -> bool {
        let offset = self.offset as usize;
        offset.is_multiple_of(8)
            && code
                .get(offset..offset + 8)
                .is_some_and(|bytes| bytes == [0; 8])
            && self
                .vacant
                .is_none_or(|vacant| vacant.is_multiple_of(4) && (vacant as usize) < code.len())
    }
}
