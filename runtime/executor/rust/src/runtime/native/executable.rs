use crate::{
    backend::RecoveryTable,
    execution::ExecutionBinding,
    recovery::RecoveryError,
    runtime::{Executable, Mapping, RareMetadata, arena::PublishData},
    source::{Isa, Segment, Source},
    target::Target,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_EXECUTABLE_ID: AtomicU64 = AtomicU64::new(1);

impl Executable {
    /// `data.recovery` 是位置无关紧凑恢复表（来自 [`Artifact::encode_recovery`] 或持久缓存）。
    pub(in crate::runtime) fn new(
        data: &PublishData<'_>,
        mapping: Arc<Mapping>,
        offset: usize,
    ) -> io::Result<Self> {
        let source = data.source;
        let segments = source.segments();
        let primary = &segments[0];
        let code_len =
            u32::try_from(data.code.len()).map_err(|_| io::Error::other("code length overflow"))?;
        let source_len = u32::try_from(primary.bytes().len())
            .map_err(|_| io::Error::other("source length overflow"))?;
        let mut payload = Vec::with_capacity(primary.bytes().len() + data.recovery.len());
        payload.extend_from_slice(primary.bytes());
        payload.extend_from_slice(data.recovery);

        let has_rare = segments.len() > 1
            || !source.reads().is_empty()
            || !data.deferred.is_empty()
            || !data.atomic_resumes.is_empty()
            || source.execution_entry().is_some();
        let rare = has_rare.then(|| {
            let extra_segments = segments[1..]
                .iter()
                .map(|segment| (segment.start(), segment.bytes().into()))
                .collect::<Vec<_>>()
                .into_boxed_slice();
            Box::new(RareMetadata {
                extra_segments,
                reads: source.reads().clone(),
                deferred: data.deferred.to_vec().into_boxed_slice(),
                atomic_resumes: data.atomic_resumes.to_vec().into_boxed_slice(),
                execution_entry: source.execution_entry(),
            })
        });

        let native_entry = data.chain_offset.map_or(0, |chain| {
            mapping.execute.as_ptr() as u64 + offset as u64 + u64::from(chain)
        });
        Ok(Self {
            id: NEXT_EXECUTABLE_ID.fetch_add(1, Ordering::Relaxed),
            entry: data.entry,
            native_entry,
            source_start: primary.start(),
            mapping,
            offset,
            payload: payload.into_boxed_slice(),
            rare,
            code_len,
            source_len,
            target: data.target,
            isa: source.isa(),
            x64_features: data.x64_features,
            soft_mmu_flags: data.soft_mmu_flags,
        })
    }

    pub(in crate::runtime) fn id(&self) -> u64 {
        self.id
    }

    pub fn entry(&self) -> u64 {
        self.entry
    }

    pub fn isa(&self) -> Isa {
        self.isa
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn code_len(&self) -> usize {
        self.code_len as usize
    }

    /// 跳转表中的产物入口地址；不可衔接的产物为 0。
    pub(in crate::runtime) fn native_entry(&self) -> u64 {
        self.native_entry
    }

    /// 本产物机器码在执行映射中的起点。
    pub(in crate::runtime) fn code_address(&self) -> u64 {
        self.mapping.execute.as_ptr() as u64 + self.offset as u64
    }

    pub(in crate::runtime) fn atomic_resume(&self, pc: u64) -> Option<u32> {
        let resumes = &self.rare.as_deref()?.atomic_resumes;
        resumes
            .binary_search_by_key(&pc, |(pc, _)| *pc)
            .ok()
            .map(|index| resumes[index].1)
    }

    pub fn source_start(&self) -> u64 {
        self.source_start
    }

    pub fn source_end(&self) -> u64 {
        if let Some((start, bytes)) = self.rare.as_deref().and_then(|r| r.extra_segments.last()) {
            start + bytes.len() as u64
        } else {
            self.source_start + u64::from(self.source_len)
        }
    }

    #[cfg(test)]
    pub(crate) fn source_byte_len(&self) -> usize {
        self.source_segments().map(|(_, bytes)| bytes.len()).sum()
    }

    /// 零分配遍历所有源码段（主段内联在 payload 前缀，额外段存在 rare 中）。
    pub(in crate::runtime) fn source_segments(&self) -> impl Iterator<Item = (u64, &[u8])> {
        let first = (self.source_start, &self.payload[..self.source_len as usize]);
        let extra = self
            .rare
            .as_deref()
            .map_or(&[][..], |rare| &rare.extra_segments)
            .iter()
            .map(|(start, bytes)| (*start, &bytes[..]));
        std::iter::once(first).chain(extra)
    }

    pub(in crate::runtime) fn source_reads(&self) -> &[Segment] {
        self.rare
            .as_deref()
            .map_or(&[], |rare| rare.reads.segments())
    }

    pub(in crate::runtime) fn deferred(&self) -> &[u64] {
        self.rare.as_deref().map_or(&[], |rare| &rare.deferred)
    }

    pub(in crate::runtime) fn execution_entry(&self) -> Option<ExecutionBinding> {
        self.rare.as_deref().and_then(|rare| rare.execution_entry)
    }

    pub(in crate::runtime) fn x64_features(&self) -> u8 {
        self.x64_features
    }

    #[inline]
    pub(in crate::runtime) fn has_soft_mmu(&self) -> bool {
        (self.soft_mmu_flags & 1) != 0
    }

    #[inline]
    pub(in crate::runtime) fn has_a64_exclusive(&self) -> bool {
        (self.soft_mmu_flags & 2) != 0
    }

    #[inline]
    pub(in crate::runtime) fn needs_atomic_sync(&self) -> bool {
        (self.soft_mmu_flags & 4) != 0
    }

    pub(in crate::runtime) fn bridge_pc(&self) -> Option<u64> {
        self.rare
            .as_deref()
            .and_then(|rare| rare.reads.bridge().map(|bridge| bridge.pc))
    }

    /// 与完整 `Source` 核对 ISA、执行入口、源码段及折叠读取是否完全一致。
    pub(in crate::runtime) fn source_matches(&self, source: &Source) -> bool {
        if self.isa != source.isa() || self.execution_entry() != source.execution_entry() {
            return false;
        }
        let segments = source.segments();
        let extra_len = self
            .rare
            .as_deref()
            .map_or(0, |rare| rare.extra_segments.len());
        if segments.len() != 1 + extra_len {
            return false;
        }
        if !self
            .source_segments()
            .zip(segments.iter())
            .all(|((start, bytes), segment)| start == segment.start() && bytes == segment.bytes())
        {
            return false;
        }
        match self.rare.as_deref() {
            Some(rare) => rare.reads == *source.reads(),
            None => source.reads().is_empty(),
        }
    }

    pub(in crate::runtime) fn decode_recovery(&self) -> Result<RecoveryTable, RecoveryError> {
        RecoveryTable::decode(self.entry, &self.payload[self.source_len as usize..])
    }

    #[cfg(test)]
    pub(crate) fn code_bytes(&self) -> &[u8] {
        // SAFETY: mapping.execute 在本 Executable 存活期间有效且可读，offset..offset+code_len 在映射内。
        unsafe {
            std::slice::from_raw_parts(
                self.mapping.execute.as_ptr().cast::<u8>().add(self.offset),
                self.code_len as usize,
            )
        }
    }

    pub(in crate::runtime) fn reconstruct_source(&self) -> Source {
        let segments: Vec<(u64, Arc<[u8]>)> = self
            .source_segments()
            .map(|(start, bytes)| (start, Arc::from(bytes)))
            .collect();
        let mut source = Source::from_segments(self.isa, segments).expect("valid published source");
        if let Some(rare) = self.rare.as_deref()
            && !rare.reads.is_empty()
        {
            source = source.with_reads(rare.reads.clone());
        }
        source
    }

    #[cfg(test)]
    pub(crate) fn source_for_test(&self) -> Source {
        self.reconstruct_source()
    }
}
