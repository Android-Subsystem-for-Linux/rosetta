//! 源码持有带 ISA 的真实字节片段；地址空洞和跳过的数据不属于代码依赖。
#![forbid(unsafe_code)]

use crate::execution::ExecutionBinding;
use std::sync::Arc;

#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub enum Isa {
    A64,
    X64,
    X86,
}

impl Isa {
    pub const COUNT: usize = 3;

    pub const fn is_x86_family(self) -> bool {
        matches!(self, Self::X64 | Self::X86)
    }

    /// 按 ISA 地址宽度推进 PC；32 位保护模式按 `u32` 回绕。
    pub const fn next_pc(self, pc: u64, length: u8) -> u64 {
        let next = pc.wrapping_add(length as u64);
        match self {
            Self::X86 => next as u32 as u64,
            Self::A64 | Self::X64 => next,
        }
    }

    /// 代码修改的发现方式区分 A64 与 x86 家族。A64 程序须以 IC IVAU 声明修改；
    /// x64/x86 没有该契约（同一线程的 store 立即对后续取指可见），来源页因此去掉
    /// 宿主写权限，写入以写故障报告给 shim。
    pub const fn watches_code_writes(self) -> bool {
        self.is_x86_family()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Source {
    isa: Isa,
    segments: Vec<Segment>,
    /// 执行映像入口不进入持久缓存，反序列化的源码总是普通代码。
    #[serde(skip)]
    execution_entry: Option<Box<ExecutionBinding>>,
    /// 折叠了 guest 数据的产物不进入持久缓存，反序列化的源码没有读取。
    #[serde(skip)]
    reads: Reads,
}

/// 产物在编译期读取的 guest 数据：产物按这些字节生成常数，运行时与来源字节一样
/// 维护一致性。只来自只有一条入口指令的产物，见 docs/subsystems/execution/cache-and-coherence.md。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    /// 按地址升序、互不重叠。
    segments: Vec<Segment>,
    bridge: Option<Bridge>,
}

/// x64 INT3 处已登记的直接调用：公开直接调用缓存中 `pc` 一项的 A64 目标与 x64 续点，
/// 取自 [`Reads`] 中的缓存槽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bridge {
    pub pc: u64,
    pub target: u64,
    pub continuation: u64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    start: u64,
    #[serde(with = "bytes")]
    bytes: Arc<[u8]>,
}

/// 字节串按 serde 的 bytes 整块编解码；默认的序列形式逐个元素访问，持久缓存的
/// 读写因此多花数倍时间。
pub(crate) mod bytes {
    pub fn serialize<S: serde::Serializer, T: AsRef<[u8]>>(
        bytes: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes.as_ref())
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>, T: From<Vec<u8>>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        struct Bytes;
        impl serde::de::Visitor<'_> for Bytes {
            type Value = Vec<u8>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a byte string")
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Vec<u8>, E> {
                Ok(bytes.to_vec())
            }
            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(bytes)
            }
        }
        deserializer.deserialize_byte_buf(Bytes).map(T::from)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error("源码为空")]
    Empty,
    #[error("源码地址范围溢出")]
    Overflow,
    #[error("A64 源码地址或长度没有四字节对齐")]
    Alignment,
    #[error("源码片段没有按地址升序排列或发生重叠")]
    Order,
}

impl Source {
    pub fn new(isa: Isa, start: u64, bytes: impl Into<Arc<[u8]>>) -> Result<Self, SourceError> {
        Ok(Self {
            isa,
            segments: vec![Segment::new(isa, start, bytes.into())?],
            execution_entry: None,
            reads: Reads::default(),
        })
    }

    /// 执行映像中的入口。身份由运行时按映射核对；同样的字节在普通映射里只是 UDF。
    pub fn for_execution_entry(start: u64, entry: ExecutionBinding) -> Result<Self, SourceError> {
        let isa = entry.entry.isa();
        let bytes: &[u8] = if isa == Isa::A64 { &[0; 4] } else { &[0; 1] };
        let mut source = Self::new(isa, start, bytes)?;
        source.execution_entry = Some(Box::new(entry));
        Ok(source)
    }

    pub fn execution_entry(&self) -> Option<ExecutionBinding> {
        self.execution_entry.as_deref().copied()
    }

    pub fn from_segments(isa: Isa, segments: Vec<(u64, Arc<[u8]>)>) -> Result<Self, SourceError> {
        if segments.is_empty() {
            return Err(SourceError::Empty);
        }
        let mut validated: Vec<Segment> = Vec::with_capacity(segments.len());
        for (start, bytes) in segments {
            let segment = Segment::new(isa, start, bytes)?;
            if validated.last().is_some_and(|last| last.end() > start) {
                return Err(SourceError::Order);
            }
            validated.push(segment);
        }
        if validated.len() == 1 {
            return Ok(Self {
                isa,
                segments: validated,
                execution_entry: None,
                reads: Reads::default(),
            });
        }
        // 每个连续 run 只复制一次；逐指令送入片段时也不反复复制已有前缀。
        let mut result = Vec::with_capacity(validated.len());
        let mut remaining = validated.into_iter().peekable();
        while let Some(mut segment) = remaining.next() {
            if remaining
                .peek()
                .is_some_and(|next| next.start == segment.end())
            {
                let mut end = segment.end();
                let mut joined = segment.bytes.to_vec();
                while remaining.peek().is_some_and(|next| next.start == end) {
                    let next = remaining.next().expect("adjacent source segment");
                    end = next.end();
                    joined.extend_from_slice(&next.bytes);
                }
                segment.bytes = joined.into();
            }
            result.push(segment);
        }
        Ok(Self {
            isa,
            segments: result,
            execution_entry: None,
            reads: Reads::default(),
        })
    }

    /// 附上编译期读取的 guest 数据；替换已有的读取。
    pub fn with_reads(mut self, reads: Reads) -> Self {
        self.reads = reads;
        self
    }

    pub fn reads(&self) -> &Reads {
        &self.reads
    }

    pub fn isa(&self) -> Isa {
        self.isa
    }
    pub fn start(&self) -> u64 {
        self.segments[0].start()
    }
    pub fn end(&self) -> u64 {
        self.segments.last().expect("nonempty source").end()
    }
    pub fn byte_len(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| segment.bytes.len())
            .sum()
    }
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }
    pub fn bytes_at(&self, pc: u64) -> Option<&[u8]> {
        let index = self
            .segments
            .partition_point(|segment| segment.start <= pc)
            .checked_sub(1)?;
        let segment = &self.segments[index];
        let offset = usize::try_from(pc - segment.start).ok()?;
        segment
            .bytes
            .get(offset..)
            .filter(|bytes| !bytes.is_empty())
    }
}

impl Reads {
    /// 读取按地址排序，相邻的合并为一段；不能重叠。
    pub fn new(reads: Vec<(u64, Arc<[u8]>)>, bridge: Option<Bridge>) -> Result<Self, SourceError> {
        let mut reads = reads;
        reads.sort_unstable_by_key(|(start, _)| *start);
        let mut segments: Vec<Segment> = Vec::with_capacity(reads.len());
        let mut merged: Option<(u64, Vec<u8>)> = None;
        let flush = |merged: &mut Option<(u64, Vec<u8>)>, segments: &mut Vec<Segment>| {
            if let Some((start, bytes)) = merged.take() {
                segments.push(Segment {
                    start,
                    bytes: bytes.into(),
                });
            }
        };
        for (start, bytes) in reads {
            // 数据没有指令对齐要求。
            let segment = Segment::new(Isa::X64, start, bytes)?;
            let last_end = merged
                .as_ref()
                .map(|(s, b)| *s + b.len() as u64)
                .or_else(|| segments.last().map(Segment::end));
            match last_end {
                Some(end) if end > segment.start => return Err(SourceError::Order),
                Some(end) if end == segment.start => {
                    let (_, buffer) = merged.get_or_insert_with(|| {
                        let previous = segments.pop().expect("adjacent segment");
                        (previous.start, previous.bytes.to_vec())
                    });
                    buffer.extend_from_slice(&segment.bytes);
                }
                _ => {
                    flush(&mut merged, &mut segments);
                    segments.push(segment);
                }
            }
        }
        flush(&mut merged, &mut segments);
        Ok(Self { segments, bridge })
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.bridge.is_none()
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn bridge(&self) -> Option<Bridge> {
        self.bridge
    }

    fn bytes_at<const N: usize>(&self, address: u64) -> Option<[u8; N]> {
        let index = self
            .segments
            .partition_point(|segment| segment.start <= address)
            .checked_sub(1)?;
        let segment = &self.segments[index];
        let offset = usize::try_from(address - segment.start).ok()?;
        segment
            .bytes
            .get(offset..offset.checked_add(N)?)?
            .try_into()
            .ok()
    }

    /// 完整落在某段读取内的 4 字节小端值。
    pub fn u32_at(&self, address: u64) -> Option<u32> {
        self.bytes_at(address).map(u32::from_le_bytes)
    }

    /// 完整落在某段读取内的 8 字节小端值。
    pub fn u64_at(&self, address: u64) -> Option<u64> {
        self.bytes_at(address).map(u64::from_le_bytes)
    }
}

impl Segment {
    fn new(isa: Isa, start: u64, bytes: Arc<[u8]>) -> Result<Self, SourceError> {
        if bytes.is_empty() {
            return Err(SourceError::Empty);
        }
        start
            .checked_add(bytes.len() as u64)
            .ok_or(SourceError::Overflow)?;
        if isa == Isa::A64 && (!start.is_multiple_of(4) || !bytes.len().is_multiple_of(4)) {
            return Err(SourceError::Alignment);
        }
        Ok(Self { start, bytes })
    }

    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}
