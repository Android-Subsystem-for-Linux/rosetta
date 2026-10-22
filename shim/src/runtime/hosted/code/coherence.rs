use super::*;
use std::ops::Range;

impl Code {
    pub(in super::super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(in super::super) fn synchronized(&mut self) -> io::Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| io::Error::other("code synchronization revision exhausted"))?;
        Ok(())
    }

    /// 单页来源使 PC 有序表本身就是区间索引，不再维护第二份页表。
    pub(in super::super) fn changed(&self, space: &AddressSpace, range: Range<u64>) -> Vec<u64> {
        let page = range.start / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        self.entries
            .range(page..range.end)
            .filter_map(|(&pc, code)| {
                let source = code.artifact().source();
                if source.end() <= range.start {
                    return None;
                }
                let unchanged = space
                    .read_source_bytes(pc, source.bytes().len())
                    .is_ok_and(|bytes| source.matches(&bytes));
                (!unchanged).then_some(pc)
            })
            .collect()
    }

    pub(in super::super) fn retire_changed(&mut self, space: &AddressSpace, range: Range<u64>) {
        for pc in self.changed(space, range) {
            self.entries.remove(&pc);
        }
    }
}
