use super::{NativeEntry, NativeSegment};
use crate::{backend::Artifact, runtime::Executable};
use std::sync::Arc;

// header/table 发布后只读；Box 保持 table 稳定，Artifact Arc 保持 expected
// 的源码字节稳定。Executable 进入 Arc/Code.entries 后才填缓存指针；运行中的
// RunControl permit 阻止删除目标 owner，writer 排空并清槽后才退休这些元数据。
unsafe impl Send for Executable {}
unsafe impl Sync for Executable {}

impl Executable {
    pub(crate) const NATIVE_OFFSET: usize = core::mem::offset_of!(Self, native);

    pub(in crate::runtime) fn new(
        artifact: Arc<Artifact>,
        mapping: Arc<crate::runtime::Mapping>,
        offset: usize,
    ) -> Self {
        let native_segments: Box<[_]> = if artifact.chain_offset().is_some() {
            artifact
                .source()
                .segments()
                .iter()
                .map(|segment| NativeSegment {
                    start: segment.start(),
                    expected: segment.bytes().as_ptr(),
                    length: segment.bytes().len(),
                })
                .collect()
        } else {
            Box::default()
        };
        let chain_pc = artifact.chain_offset().map_or(0, |chain| {
            mapping.execute.as_ptr() as u64 + offset as u64 + u64::from(chain)
        });
        let native = NativeEntry {
            guest_pc: artifact.entry(),
            chain_pc,
            segments: native_segments.as_ptr(),
            count: native_segments.len(),
        };
        Self {
            artifact,
            mapping,
            offset,
            native,
            _native_segments: native_segments,
        }
    }

    pub fn artifact(&self) -> &Artifact {
        &self.artifact
    }

    pub(in crate::runtime) fn native_entry(&self) -> *mut NativeEntry {
        // AtomicPtr 仅传输 immutable header 地址，native helper 不写该 header。
        std::ptr::from_ref(&self.native).cast_mut()
    }
}
