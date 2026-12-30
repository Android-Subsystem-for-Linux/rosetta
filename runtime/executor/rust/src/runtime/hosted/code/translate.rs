//! 锁外产物准备（`Translator` / `Prepared`）与强类型编译错误（保留 `CompileError::Unsupported`）。
use super::*;
use crate::backend::CompileError;

#[derive(Debug)]
pub(in crate::runtime::hosted) enum TranslateError {
    /// 编译器不支持该指令或当前 `Target` 缺少对应宿主能力；x86/x64 托管路径须降级或返回
    /// `ExecutionExit::Unsupported`，绝不中止 Executor。
    Unsupported(&'static str),
    /// 其余编译/发布错误（含代码区 `OutOfMemory` 或编码失败）。
    Io(io::Error),
}

impl From<io::Error> for TranslateError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl TranslateError {
    pub(in crate::runtime::hosted) fn into_io(self) -> io::Error {
        match self {
            Self::Unsupported(reason) => io::Error::new(
                io::ErrorKind::Unsupported,
                CompileError::Unsupported(reason),
            ),
            Self::Io(error) => error,
        }
    }
}

/// 取得产物：持久缓存命中或新编译。结果只取决于 Block 与编译条件，不读 Code 的
/// 状态，执行线程在 Code 锁外调用；其他线程的入场与发布不必等在编译后面。
#[derive(Clone)]
pub(in crate::runtime::hosted) struct Translator {
    pub(super) pool: Arc<CachePool>,
}

pub(super) enum PreparedBody {
    Compiled {
        artifact: Artifact,
        recovery: Box<[u8]>,
        /// 新编译且可写入持久缓存时的目标缓存实例、精确键与预扫描快速键。
        store: Option<(Arc<Cache>, u128, u64)>,
    },
    Cached(MaterializedPackage),
}

/// 已取得、恢复表已编码（或命中零解码缓存）、尚未发布的产物。
pub(in crate::runtime::hosted) struct Prepared {
    pub(super) body: PreparedBody,
}

impl Prepared {
    pub(in crate::runtime::hosted) fn source(&self) -> &Source {
        match &self.body {
            PreparedBody::Compiled { artifact, .. } => artifact.source(),
            PreparedBody::Cached(package) => &package.source,
        }
    }

    pub(in crate::runtime::hosted) fn needs_atomic_sync(&self) -> bool {
        match &self.body {
            PreparedBody::Compiled { artifact, .. } => artifact.needs_atomic_sync(),
            PreparedBody::Cached(_) => false,
        }
    }
}

impl Translator {
    /// `Block::scan` 前置快速查询：按 `target` 选定缓存池实例，在无锁共享 `mmap` 表探测并精确校验源码字节。
    pub(in crate::runtime::hosted) fn try_fast_cached(
        &self,
        target: Target,
        isa: Isa,
        entry: u64,
        fast_key: u64,
        read_segments: impl FnMut(&[(i64, u32)]) -> Option<Source>,
    ) -> Option<Prepared> {
        let cache = self.pool.cache_for(target)?;
        let package = cache.candidate_fast(isa, entry, fast_key, read_segments)?;
        Some(Prepared {
            body: PreparedBody::Cached(package),
        })
    }

    #[cfg(test)]
    pub(in crate::runtime::hosted) fn translate(
        &self,
        block: Block,
        target: Target,
        persistent: bool,
    ) -> Result<Prepared, TranslateError> {
        self.translate_with_mode(block, target, persistent, SoftMmuMode::Direct, None)
    }

    pub(in crate::runtime::hosted) fn translate_with_mode(
        &self,
        block: Block,
        target: Target,
        persistent: bool,
        mode: SoftMmuMode<'_>,
        tso_unaligned: Option<&BTreeSet<u64>>,
    ) -> Result<Prepared, TranslateError> {
        let source = block.source();
        if source.end() - source.start() > MAX_SOURCE_BYTES as u64 {
            return Err(TranslateError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Hosted source exceeds its compilation span budget",
            )));
        }
        let persistent = persistent
            && mode.is_direct()
            && tso_unaligned.is_none()
            && Cache::holds(block.instructions().len())
            && source.execution_entry().is_none()
            && source.reads().is_empty();
        // 始终基于反汇编后的真实 Source 字节计算 fast_key，避免短于 FAST_PREFIX_BYTES 的块
        // 把块尾后的相邻字节混入持久缓存键而导致未命中或重复写槽。
        let store = persistent
            .then(|| self.pool.cache_for(target))
            .flatten()
            .map(|cache| {
                let exact = Cache::key(block.entry(), source, block.deferred());
                let fast = Cache::fast_key_for_source(block.entry(), source);
                (cache, exact, fast)
            });
        if let Some((cache, key, fast)) = &store
            && let Some(package) =
                cache.candidate(*key, *fast, block.entry(), source, block.deferred())
        {
            return Ok(Prepared {
                body: PreparedBody::Cached(package),
            });
        }
        let artifact = Compiler::compile_block_with_tso(block, target, mode, tso_unaligned)
            .map_err(|error| match error {
                CompileError::Unsupported(reason) => TranslateError::Unsupported(reason),
                other => TranslateError::Io(io::Error::other(other)),
            })?;
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        Ok(Prepared {
            body: PreparedBody::Compiled {
                artifact,
                recovery,
                store,
            },
        })
    }
}
