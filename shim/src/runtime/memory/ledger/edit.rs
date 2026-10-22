//! 区间编辑与局部合并；分裂始终保留映射来源及协议固定性质。
use super::*;

impl Ledger {
    pub(super) fn edit(
        &mut self,
        range: Range<u64>,
        change: Option<Change>,
    ) -> Result<(), LedgerError> {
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
            if let Some(change) = change {
                let begin = start.max(range.start);
                let mut middle = entry.clone();
                middle.offset += begin - start;
                middle.end = entry.end.min(range.end);
                match change {
                    Change::Protection(protection) => middle.protection = protection,
                    Change::Protocol => middle.protocol = true,
                }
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

    pub(super) fn normalize(&mut self, range: Range<u64>) {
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
