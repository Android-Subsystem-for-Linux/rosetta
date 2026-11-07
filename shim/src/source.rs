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
}

impl Isa {
    /// 代码修改的发现方式是两种 ISA 在运行时唯一的差别。A64 程序须以
    /// IC IVAU 声明修改；x64 没有该契约（同一线程的 store 立即对后续取指
    /// 可见），来源页因此去掉宿主写权限，写入以写故障报告给 shim。
    pub const fn watches_code_writes(self) -> bool {
        matches!(self, Self::X64)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Source {
    isa: Isa,
    segments: Vec<Segment>,
    /// 执行映像入口不进入持久缓存，反序列化的源码总是普通代码。
    #[serde(skip)]
    execution_entry: Option<ExecutionBinding>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    start: u64,
    bytes: Arc<[u8]>,
}

#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, thiserror::Error,
)]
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
        })
    }

    /// 执行映像中的入口。身份由运行时按映射核对；同样的字节在普通映射里只是 UDF。
    pub fn for_execution_entry(start: u64, entry: ExecutionBinding) -> Result<Self, SourceError> {
        let mut source = Self::new(Isa::A64, start, [0_u8; 4].as_slice())?;
        source.execution_entry = Some(entry);
        Ok(source)
    }

    pub fn execution_entry(&self) -> Option<ExecutionBinding> {
        self.execution_entry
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
        })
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
