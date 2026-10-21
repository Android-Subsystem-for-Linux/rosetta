//! 已确认原生映射结果的区间簿；不推断系统调用是否原子提交。
#![forbid(unsafe_code)]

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
    pub flags: i32,
    pub resource: Option<Arc<FileResource>>,
}

impl Entry {
    fn joins(&self, start: u64, next: u64, right: &Self) -> bool {
        self.end == next
            && self.offset.checked_add(self.end - start) == Some(right.offset)
            && self.protection == right.protection
            && self.flags == right.flags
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
        self.edit(range.clone(), Some(protection))?;
        self.normalize(range);
        Ok(())
    }

    fn edit(&mut self, range: Range<u64>, protection: Option<i32>) -> Result<(), LedgerError> {
        if range.start > range.end {
            return Err(LedgerError::InvalidRange);
        }
        for (start, entry) in self.overlapping(range.clone()) {
            self.entries.remove(&start);
            if start < range.start {
                let mut left = entry.clone();
                left.end = range.start;
                self.entries.insert(start, left);
            }
            if let Some(protection) = protection {
                let begin = start.max(range.start);
                let mut middle = entry.clone();
                middle.offset += begin - start;
                middle.end = entry.end.min(range.end);
                middle.protection = protection;
                self.entries.insert(begin, middle);
            }
            if range.end < entry.end {
                let mut right = entry;
                // 子段始终位于已校验的原区间内，偏移加法不会溢出。
                right.offset += range.end - start;
                self.entries.insert(range.end, right);
            }
        }
        Ok(())
    }

    fn normalize(&mut self, range: Range<u64>) {
        if range.start >= range.end {
            return;
        }
        let Some((&mut_start, _)) = self
            .entries
            .range(..range.start)
            .next_back()
            .or_else(|| self.entries.range(range.start..).next())
        else {
            return;
        };
        let mut start = mut_start;
        while let Some((&next, right)) = self
            .entries
            .range((Bound::Excluded(start), Bound::Unbounded))
            .next()
        {
            if self.entries[&start].joins(start, next, right) {
                let end = right.end;
                self.entries.remove(&next);
                self.entries.get_mut(&start).unwrap().end = end;
            } else if next >= range.end {
                break;
            } else {
                start = next;
            }
        }
    }
}

#[cfg(test)]
mod tests;
