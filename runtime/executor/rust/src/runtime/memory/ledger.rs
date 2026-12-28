//! 已确认原生映射结果的区间簿；不推断系统调用是否原子提交。
#![forbid(unsafe_code)]

mod edit;

use crate::runtime::files::FileResource;
use std::{
    collections::BTreeMap,
    ops::{Bound, Range},
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct Entry {
    pub end: u64,
    pub offset: u64,
    pub protection: i32,
    pub protocol: bool,
    pub flags: i32,
    /// `MAP_PRIVATE` 匿名映射或曾以可写方式建立的 `MAP_PRIVATE` 文件映射：
    /// 即使后续降权为只读也保留私有 CoW 脏页语义，在 16 KiB M2 中须使用不可淘汰的固定私有槽。
    pub private_dirty: bool,
    pub resource: Option<Arc<FileResource>>,
}

impl Entry {
    fn joins(&self, start: u64, next: u64, right: &Self) -> bool {
        self.end == next
            && self.offset.checked_add(self.end - start) == Some(right.offset)
            && self.protection == right.protection
            && self.protocol == right.protocol
            && self.flags == right.flags
            && self.private_dirty == right.private_dirty
            && match (&self.resource, &right.resource) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(super) enum LedgerError {
    #[error("mapping range is reversed or empty")]
    InvalidRange,
    #[error("mapping resource offset overflows")]
    OffsetOverflow,
}

#[derive(Clone, Copy)]
enum Change {
    Protection(i32),
    Protocol,
}

/// 起点只作为 key 保存；区间互不重叠，且资源偏移覆盖整个区间。
#[derive(Default)]
pub(super) struct Ledger {
    entries: BTreeMap<u64, Entry>,
}

impl Ledger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, address: u64) -> Option<(u64, &Entry)> {
        self.entries
            .range(..=address)
            .next_back()
            .filter(|(_, entry)| address < entry.end)
            .map(|(&start, entry)| (start, entry))
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, &Entry)> {
        self.entries.iter().map(|(&start, entry)| (start, entry))
    }

    /// 只克隆实际相交项，按起点升序返回。空/反向范围没有相交项。
    pub fn overlapping(&self, range: Range<u64>) -> Vec<(u64, Entry)> {
        if range.start >= range.end {
            return Vec::new();
        }
        // 不重叠区间的 end 随起点严格递增，遇到左侧首个不相交项即可结束。
        let mut entries: Vec<_> = self
            .entries
            .range(..range.end)
            .rev()
            .take_while(|(_, entry)| entry.end > range.start)
            .map(|(&start, entry)| (start, entry.clone()))
            .collect();
        entries.reverse();
        entries
    }

    pub fn replace(&mut self, start: u64, entry: Entry) -> Result<(), LedgerError> {
        if start >= entry.end {
            return Err(LedgerError::InvalidRange);
        }
        entry
            .offset
            .checked_add(entry.end - start)
            .ok_or(LedgerError::OffsetOverflow)?;
        // 新项的全部参数已经校验；edit 不可能再因范围无效而失败。
        let range = start..entry.end;
        self.edit(range.clone(), None)?;
        self.entries.insert(start, entry);
        self.normalize(range);
        Ok(())
    }

    pub fn remove(&mut self, range: Range<u64>) -> Result<(), LedgerError> {
        self.edit(range.clone(), None)?;
        self.normalize(range);
        Ok(())
    }

    /// 只修改已有映射；缺口本身不产生或推断原生错误。
    pub fn protect(&mut self, range: Range<u64>, protection: i32) -> Result<(), LedgerError> {
        self.edit(range.clone(), Some(Change::Protection(protection)))?;
        self.normalize(range);
        Ok(())
    }

    /// 调用方已验证完整覆盖；此处只标记已有区间，不填补缺口。
    pub fn pin_protocol(&mut self, range: Range<u64>) -> Result<(), LedgerError> {
        self.edit(range.clone(), Some(Change::Protocol))?;
        self.normalize(range);
        Ok(())
    }

    /// 不克隆资源或分配临时区间；在任何原生编辑开始之前检查。
    pub fn protocol_overlaps(&self, range: Range<u64>) -> bool {
        self.any_overlapping(range, |entry| entry.protocol)
    }

    pub fn executable_overlaps(&self, range: Range<u64>) -> bool {
        self.any_overlapping(range, |entry| entry.protection & libc::PROT_EXEC != 0)
    }

    fn any_overlapping(&self, range: Range<u64>, matches: impl Fn(&Entry) -> bool) -> bool {
        range.start < range.end
            && self
                .entries
                .range(..range.end)
                .rev()
                .take_while(|(_, entry)| entry.end > range.start)
                .any(|(_, entry)| matches(entry))
    }
}

#[cfg(test)]
mod tests;
