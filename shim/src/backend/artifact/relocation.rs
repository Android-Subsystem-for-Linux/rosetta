//! 随产物重定位的 guest PC 派生常数。

/// 随产物重定位的 guest PC 派生常数：offset 处是 MOVZ，其后依次是 [`PcEncoding::shifts`]
/// 各半字的 MOVK。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestPcRelocation {
    pub offset: u32,
    pub value: u64,
    pub encoding: PcEncoding,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcEncoding {
    Address,
    /// 跳转表根槽的字节偏移。
    RootSlot,
    /// 该 ISA 跳转表叶槽的字节偏移。
    LeafSlot(crate::source::Isa),
}

impl PcEncoding {
    /// None 表示 pc 超出跳转表范围，槽偏移没有意义。
    pub(in crate::backend) fn encode(self, pc: u64) -> Option<u64> {
        use crate::state::JumpLayout;
        match self {
            Self::Address => Some(pc),
            _ if pc >> JumpLayout::GUEST_BITS != 0 => None,
            Self::RootSlot => Some(JumpLayout::root_index(pc) as u64 * 8),
            Self::LeafSlot(isa) => Some(JumpLayout::leaf_index(isa, pc) as u64 * 8),
        }
    }

    /// MOVZ 之后由 MOVK 装载的半字位移。地址只装非零半字（同 `Compiler::movz_constant`），
    /// 重定位后需要新半字时放弃；槽偏移不超过 2^23，固定两条，任何重定位都放得下。
    pub(in crate::backend) fn shifts(self, value: u64) -> impl Iterator<Item = u32> {
        let fixed = self != Self::Address;
        [16, 32, 48].into_iter().filter(move |&shift| {
            if fixed {
                shift == 16
            } else {
                (value >> shift) & 0xffff != 0
            }
        })
    }
}

impl GuestPcRelocation {
    /// 序列中每条指令的字节偏移与所装载半字的位移。
    fn words(&self) -> Option<impl Iterator<Item = (usize, u32)>> {
        let value = self.encoding.encode(self.value)?;
        let first = self.offset as usize;
        Some(
            std::iter::once((first, 0)).chain(
                self.encoding
                    .shifts(value)
                    .enumerate()
                    .map(move |(index, shift)| (first + 4 * (index + 1), shift)),
            ),
        )
    }

    /// 64 位 MOVZ（hw=0）或给定半字的 MOVK，立即数等于 value 对应半字。
    fn matches(word: u32, shift: u32, value: u64) -> bool {
        let opcode = if shift == 0 { 0xd280_0000 } else { 0xf280_0000 };
        word & 0xffe0_0000 == opcode | ((shift / 16) << 21)
            && (word >> 5) & 0xffff == ((value >> shift) & 0xffff) as u32
    }

    pub(super) fn validate(&self, code: &[u8]) -> bool {
        let (Some(words), Some(value)) = (self.words(), self.encoding.encode(self.value)) else {
            return false;
        };
        if !self.offset.is_multiple_of(4) {
            return false;
        }
        let mut register = None;
        for (offset, shift) in words {
            let Some(word) = code.get(offset..offset + 4) else {
                return false;
            };
            let word = u32::from_le_bytes(word.try_into().expect("four bytes"));
            if !Self::matches(word, shift, value) || *register.get_or_insert(word & 31) != word & 31
            {
                return false;
            }
        }
        true
    }

    /// 把序列改写为 pc 的编码值；新值需要原序列没有的半字时返回 None。
    pub(super) fn patch(&self, code: &mut [u8], pc: u64) -> Option<()> {
        let value = self.encoding.encode(pc)?;
        let mut covered = 0xffff_u64;
        for (offset, shift) in self.words()? {
            let bytes = code.get_mut(offset..offset + 4)?;
            let word = u32::from_le_bytes(bytes.try_into().ok()?);
            let word = (word & !(0xffff << 5)) | ((((value >> shift) & 0xffff) as u32) << 5);
            bytes.copy_from_slice(&word.to_le_bytes());
            covered |= 0xffff << shift;
        }
        (value & !covered == 0).then_some(())
    }
}
