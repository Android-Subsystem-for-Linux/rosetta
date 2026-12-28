use super::*;
use crate::runtime::memory::AddressSpace;
use std::ops::{Bound, Range};

pub(super) type KeyWindow = (Bound<(u64, Isa)>, Bound<(u64, Isa)>);

impl Code {
    fn deferred_ready_with(
        space: &AddressSpace,
        deferred: &[u64],
        fixup: crate::runtime::signal::SourceFixup,
    ) -> bool {
        deferred.iter().any(|&pc| {
            !space.is_execution_mapping(pc).unwrap_or(false)
                && space.is_code_readable_with(pc, fixup)
        })
    }

    /// # Safety
    /// 与 AddressSpace::matches_code 相同；生产调用来自已完成 BirthMask::execution
    /// 和 ExecutionThread 登记的 native 循环，持有执行许可或暂停编辑权。
    pub(in super::super) unsafe fn runnable(space: &AddressSpace, code: &Executable) -> bool {
        if space.execution_entry(code.entry(), code.isa()).ok() != Some(code.execution_entry()) {
            return false;
        }
        if code.isa() == Isa::X64
            && code.source_segments().any(|(start, bytes)| {
                space
                    .range_has_native_code(start, bytes.len() as u64)
                    .unwrap_or(true)
            })
        {
            return false;
        }
        if let Some(bridge_pc) = code.bridge_pc()
            && bridge_pc != code.entry()
            && ((code.isa() == Isa::X64 && space.is_native_code(bridge_pc).unwrap_or(true))
                // SAFETY: 沿用 `runnable` 前提：已放行同步信号并持有执行或编辑许可。
                || !unsafe { space.matches_code(bridge_pc, &[0xcc]) })
        {
            return false;
        }
        code.source_segments().all(|(start, bytes)| {
            // SAFETY: 沿用 `runnable` 前提：已放行同步信号并持有执行或编辑许可。
            unsafe { space.matches_code(start, bytes) }
        }) && code.source_reads().iter().all(|segment| {
            // SAFETY: 沿用 `runnable` 前提：已放行同步信号并持有执行或编辑许可。
            unsafe { space.matches_data(segment.start(), segment.bytes()) }
        }) && !code.deferred().iter().any(|&pc| {
            !space.is_execution_mapping(pc).unwrap_or(false)
                // SAFETY: 调用方持有地址空间执行许可，已放行同步信号。
                && unsafe { space.code_readable(pc) }
        })
    }

    /// 入场核对：来源字节与执行权限仍成立时返回产物，否则撤销并返回 None，
    /// 调用方按当前字节重编。
    ///
    /// # Safety
    /// 与 runnable 相同。
    pub(in super::super) unsafe fn validate(
        &mut self,
        space: &AddressSpace,
        entry: u64,
        isa: Isa,
    ) -> Option<Arc<Executable>> {
        let current = self.get(entry, isa)?;
        // SAFETY: 沿用 `validate` 前提。
        if unsafe { Self::runnable(space, &current) } {
            return Some(current);
        }
        self.revoke(entry, isa);
        None
    }

    /// 撤销一个产物：从目录与原生索引移除，不等待执行者。仍在执行旧机器码的
    /// 线程在下一个产物出口回到分派器并错过索引；旧 owner 留到下一次排空。
    pub(in super::super) fn revoke(&mut self, entry: u64, isa: Isa) {
        if let Some(code) = self.entries.remove(&(entry, isa)) {
            let admit = Self::admit_entry_for(self.target, &code);
            self.arena.withdraw(isa, entry, admit);
            self.admitted.remove(&(entry, isa));
            for (start, bytes) in code.source_segments() {
                let first = start / AddressSpace::PAGE_SIZE;
                let last = (start + bytes.len() as u64 - 1) / AddressSpace::PAGE_SIZE;
                self.rewritten
                    .extend((first..=last).map(|page| page * AddressSpace::PAGE_SIZE));
            }
            self.retired.push(code);
        }
    }

    /// 来源是否落在曾因失效撤销产物的页上；见 `rewritten`。
    pub(super) fn rewritten_source(&self, source: &Source) -> bool {
        source.segments().iter().any(|segment| {
            let page = segment.start() / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
            self.rewritten.range(page..segment.end()).next().is_some()
        })
    }

    /// 映射或写入可能使来源或折叠的数据改变时只撤下原生准入，保留产物；下一次从
    /// Rust 入场时按实际字节与权限重验，未改变的产物直接重新准入。
    pub(in super::super) fn unadmit(&mut self, range: Range<u64>) {
        let withdrawn: Vec<_> = self
            .admitted_overlapping(range.clone())
            .chain(self.admitted_readers(range))
            .collect();
        self.withdraw(withdrawn);
    }

    /// Sentry 经自己的映射写入监视页，不经过写保护：来源与 range 相交的产物撤下准入，
    /// 折叠了 range 内数据的产物只在读到的字节确已改变时撤下。
    pub(in super::super) fn unadmit_written(&mut self, space: &AddressSpace, range: Range<u64>) {
        let fixup = crate::runtime::signal::Registration::source_fixup();
        let changed = |code: &Arc<Executable>| {
            code.source_reads().iter().any(|segment| {
                !space.source_bytes_match_with(segment.start(), segment.bytes(), fixup)
            })
        };
        let withdrawn: Vec<_> = self
            .admitted_overlapping(range.clone())
            .chain(
                self.admitted_readers(range)
                    .filter(|key| self.entries.get(key).is_some_and(changed)),
            )
            .collect();
        self.withdraw(withdrawn);
    }

    fn withdraw(&mut self, keys: Vec<(u64, Isa)>) {
        let target = self.target;
        let entries = &self.entries;
        self.arena
            .withdraw_batch(keys.iter().filter_map(|key @ &(entry, isa)| {
                entries
                    .get(key)
                    .map(|code| (isa, entry, Self::admit_entry_for(target, code)))
            }));
        for key in keys {
            self.admitted.remove(&key);
        }
    }

    /// 已准入、来源或延迟边与 range 相交的产物。
    fn admitted_overlapping(&self, range: Range<u64>) -> impl Iterator<Item = (u64, Isa)> + '_ {
        self.admitted
            .range(Self::window(range.clone()))
            .filter(move |key| {
                self.entries
                    .get(key)
                    .is_some_and(|code| Self::depends_on(code, range.clone()))
            })
            .copied()
    }

    /// 已准入、折叠了 range 内数据的产物。
    fn admitted_readers(&self, range: Range<u64>) -> impl Iterator<Item = (u64, Isa)> + '_ {
        Self::readers(&self.entries, &self.readers, range)
            .map(|(&key, _)| key)
            .filter(|key| self.admitted.contains(key))
    }

    /// 调用方持 RunControl 写许可且已排空全部执行者。
    pub(in super::super) fn release_retired(&mut self) {
        self.retired.clear();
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

    /// 来源或延迟边与 range 相交的产物。entry 可处在来源中间；按同一跨度预算
    /// 查两侧，不扫描整表或另建页表。
    pub(super) fn overlapping(
        entries: &BTreeMap<(u64, Isa), Arc<Executable>>,
        range: Range<u64>,
    ) -> impl Iterator<Item = (&(u64, Isa), &Arc<Executable>)> {
        entries
            .range(Self::window(range.clone()))
            .filter(move |(_, code)| Self::depends_on(code, range.clone()))
    }

    /// 入口可能与 range 相交的键范围：入口可在来源中间，按跨度预算向两侧放宽。
    pub(super) fn window(range: Range<u64>) -> KeyWindow {
        if range.start >= range.end {
            return (
                Bound::Included((0, Isa::A64)),
                Bound::Excluded((0, Isa::A64)),
            );
        }
        let first = range.start.saturating_sub(MAX_SOURCE_BYTES as u64);
        let upper = range
            .end
            .checked_add(MAX_SOURCE_BYTES as u64)
            .map_or(Bound::Unbounded, |last| Bound::Excluded((last, Isa::A64)));
        (Bound::Included((first, Isa::A64)), upper)
    }

    /// 折叠了 range 内数据的产物；见 `readers`。
    fn readers<'a>(
        entries: &'a BTreeMap<(u64, Isa), Arc<Executable>>,
        readers: &'a BTreeSet<(u64, u64, Isa)>,
        range: Range<u64>,
    ) -> impl Iterator<Item = (&'a (u64, Isa), &'a Arc<Executable>)> {
        let bounds = if range.start >= range.end {
            (0, 0, Isa::A64)..(0, 0, Isa::A64)
        } else {
            let first = range.start & !(AddressSpace::PAGE_SIZE - 1);
            (first, 0, Isa::A64)..(range.end, 0, Isa::A64)
        };
        readers
            .range(bounds)
            .filter_map(|&(_, entry, isa)| entries.get_key_value(&(entry, isa)))
            .filter(move |(_, code)| Self::reads_in(code, range.clone()))
    }

    fn reads_in(code: &Executable, range: Range<u64>) -> bool {
        code.source_reads()
            .iter()
            .any(|segment| segment.start() < range.end && segment.end() > range.start)
    }

    /// 产物的来源字节、折叠的数据或延迟边是否落在 range 内。
    pub(in super::super) fn depends_on(code: &Executable, range: Range<u64>) -> bool {
        code.source_segments()
            .any(|(start, bytes)| start < range.end && start + bytes.len() as u64 > range.start)
            || Self::reads_in(code, range.clone())
            || code
                .deferred()
                .iter()
                .any(|&pc| pc < range.end && pc.saturating_add(4) > range.start)
    }

    /// 与 range 相交、且字节确已改变或延迟边已可读的产物。IC 是字节一致性
    /// 维护；合法 RW 阶段不等于来源已变化。
    pub(in super::super) fn changed(
        &self,
        space: &AddressSpace,
        range: Range<u64>,
    ) -> Vec<(u64, Isa)> {
        let fixup = crate::runtime::signal::Registration::source_fixup();
        Self::overlapping(&self.entries, range)
            .filter(|(_, code)| {
                (code.isa() == Isa::X64
                    && code.source_segments().any(|(start, bytes)| {
                        space
                            .range_has_native_code(start, bytes.len() as u64)
                            .unwrap_or(true)
                    }))
                    || !code.source_segments().all(|(start, expected)| {
                        space.source_bytes_match_with(start, expected, fixup)
                    })
                    || Self::deferred_ready_with(space, code.deferred(), fixup)
            })
            .map(|(&key, _)| key)
            .collect()
    }

    pub(in super::super) fn retire_changed(&mut self, space: &AddressSpace, range: Range<u64>) {
        let mut removed = Vec::new();
        for key @ (entry, isa) in self.changed(space, range) {
            if let Some(code) = self.entries.remove(&key) {
                self.admitted.remove(&key);
                for (start, bytes) in code.source_segments() {
                    let first = start / AddressSpace::PAGE_SIZE;
                    let last = (start + bytes.len() as u64 - 1) / AddressSpace::PAGE_SIZE;
                    self.rewritten
                        .extend((first..=last).map(|page| page * AddressSpace::PAGE_SIZE));
                }
                removed.push((isa, entry, code));
            }
        }
        let target = self.target;
        self.arena.withdraw_batch(
            removed
                .iter()
                .map(|(isa, entry, code)| (*isa, *entry, Self::admit_entry_for(target, code))),
        );
        self.retired
            .extend(removed.into_iter().map(|(_, _, code)| code));
    }
}
