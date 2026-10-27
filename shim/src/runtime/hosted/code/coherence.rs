use super::*;
use crate::runtime::memory::AddressSpace;
use std::ops::Range;

impl Code {
    pub(in super::super) fn deferred_ready(space: &AddressSpace, deferred: &[u64]) -> bool {
        deferred
            .iter()
            .any(|&pc| space.read_code(pc, 4).is_ok_and(|bytes| bytes.len() == 4))
    }

    /// # Safety
    /// 与 AddressSpace::matches_code 相同；生产调用来自已完成 BirthMask::execution
    /// 和 ExecutionThread 登记的 native 循环，持有执行许可或暂停编辑权。
    pub(in super::super) unsafe fn runnable(space: &AddressSpace, code: &Executable) -> bool {
        code.artifact()
            .source()
            .segments()
            .iter()
            .all(|segment| unsafe { space.matches_code(segment.start(), segment.bytes()) })
            && !code
                .artifact()
                .deferred()
                .iter()
                .any(|&pc| unsafe { space.code_readable(pc) })
    }

    /// 入场发现依赖失效后，在 writer 下重验当前 entry；保留已替换的正确产物。
    ///
    /// # Safety
    /// 与 runnable 相同的信号前提；调用方必须持 RunControl 暂停 writer，
    /// 已排空全部执行许可，清槽后才可释放 native header 的强 owner。
    pub(in super::super) unsafe fn refresh(&mut self, entry: u64, isa: Isa, space: &AddressSpace) {
        if self
            .entries
            .get(&(entry, isa))
            .is_some_and(|code| !unsafe { Self::runnable(space, code) })
        {
            self.clear_native();
            self.entries.remove(&(entry, isa));
        }
    }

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

    /// entry 可处在来源中间；按同一跨度预算查两侧，不扫描整表或另建页表。
    pub(in super::super) fn changed(
        &self,
        space: &AddressSpace,
        range: Range<u64>,
    ) -> Vec<(u64, Isa)> {
        if range.start >= range.end {
            return Vec::new();
        }
        let first = range.start.saturating_sub(MAX_SOURCE_BYTES as u64);
        let last = range.end.saturating_add(MAX_SOURCE_BYTES as u64);
        self.entries
            .range((first, Isa::A64)..(last, Isa::A64))
            .filter_map(|(&(pc, isa), code)| {
                let source = code.artifact().source();
                let overlaps = source
                    .segments()
                    .iter()
                    .any(|segment| segment.start() < range.end && segment.end() > range.start);
                let deferred = code.artifact().deferred();
                if !overlaps
                    && !deferred
                        .iter()
                        .any(|&pc| pc < range.end && pc.saturating_add(4) > range.start)
                {
                    return None;
                }
                // IC 是字节一致性维护；合法 RW 阶段不等于来源已变化。
                let unchanged = source.segments().iter().all(|segment| {
                    space
                        .read_source_bytes(segment.start(), segment.bytes().len())
                        .is_ok_and(|bytes| segment.bytes() == bytes)
                }) && !Self::deferred_ready(space, deferred);
                (!unchanged).then_some((pc, isa))
            })
            .collect()
    }

    /// 调用方处于已有 RunControl writer；原生读者排空后才能清槽并退休 owner。
    pub(in super::super) fn retire_changed(&mut self, space: &AddressSpace, range: Range<u64>) {
        let changed = self.changed(space, range);
        if !changed.is_empty() {
            self.clear_native();
        }
        for key in changed {
            self.entries.remove(&key);
        }
    }
}
