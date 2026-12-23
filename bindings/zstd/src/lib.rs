//! 薄安全封装 `libzstd` 1.6.0：提供字典单块压缩/解压（无魔数帧、线程局部复用上下文）、
//! 标准独立帧压缩/解压上下文、标准帧流式解压上下文（支持 `--long` 大窗口上限配置），
//! 以及官方 Zstd Seekable Format 索引表编解码。
//! 底层 C 符号全部由 `build.rs` 经 `bindgen` 从 `zstd.h` 生成，无手写 `extern "C"`。

mod frame;
pub mod seekable;
mod stream;

pub use frame::{FrameCompressor, FrameDecompressor};
pub use stream::{StreamDecompressor, StreamReader};

use std::{
    cell::RefCell,
    ffi::{CStr, c_int},
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    reason = "bindgen generated C FFI bindings for zstd.h"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/zstd_sys.rs"));
}

#[cfg(feature = "dict-builder")]
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    reason = "bindgen generated C FFI bindings for zdict.h"
)]
mod dict_sys {
    include!(concat!(env!("OUT_DIR"), "/zdict_sys.rs"));
}

static NEXT_DICT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ZstdError {
    message: &'static str,
}

impl ZstdError {
    fn from_code(code: usize) -> Self {
        // SAFETY: `ZSTD_getErrorName` 返回指向静态只读 NUL 结尾 C 字符串的指针，生命周期为 `'static`。
        let ptr = unsafe { sys::ZSTD_getErrorName(code) };
        let message = if ptr.is_null() {
            "unknown zstd error"
        } else {
            // SAFETY: `ptr` 非空且由 libzstd 静态表保证为合法 UTF-8/ASCII NUL 结尾字符串。
            unsafe { CStr::from_ptr(ptr) }
                .to_str()
                .unwrap_or("invalid zstd error message")
        };
        Self { message }
    }

    #[cfg(feature = "dict-builder")]
    fn from_dict_code(code: usize) -> Self {
        // SAFETY: `ZDICT_getErrorName` 返回指向静态只读 NUL 结尾 C 字符串的指针，生命周期为 `'static`。
        let ptr = unsafe { dict_sys::ZDICT_getErrorName(code) };
        let message = if ptr.is_null() {
            "unknown zdict error"
        } else {
            // SAFETY: `ptr` 非空且由 libzstd 静态表保证为合法 UTF-8/ASCII NUL 结尾字符串。
            unsafe { CStr::from_ptr(ptr) }
                .to_str()
                .unwrap_or("invalid zdict error message")
        };
        Self { message }
    }
}

fn check(code: usize) -> Result<usize, ZstdError> {
    // SAFETY: `ZSTD_isError` 是无副作用纯函数，接受任意 `size_t`。
    if unsafe { sys::ZSTD_isError(code) } != 0 {
        Err(ZstdError::from_code(code))
    } else {
        Ok(code)
    }
}

/// 预消化只读压缩字典，可跨线程并发共享给多个 `CCtx` 引用。
pub struct CDict {
    ptr: NonNull<sys::ZSTD_CDict>,
    id: u64,
}

// SAFETY: `zstd.h` 明确契约 `ZSTD_CDict` 构造后完全只读，可被多个线程的 `ZSTD_CCtx` 并发只读引用。
unsafe impl Send for CDict {}
// SAFETY: 同上，`ZSTD_CDict` 在并发引用期间不发生任何内部可变写。
unsafe impl Sync for CDict {}

impl CDict {
    pub fn new(dict: &[u8], level: i32) -> Result<Self, ZstdError> {
        // SAFETY: `dict` 在调用期间有效可读；`ZSTD_createCDict` 会拷贝/消化字典内容，不保留输入切片借用。
        let ptr =
            unsafe { sys::ZSTD_createCDict(dict.as_ptr().cast(), dict.len(), level as c_int) };
        let ptr = NonNull::new(ptr).ok_or(ZstdError {
            message: "failed to allocate ZSTD_CDict",
        })?;
        Ok(Self {
            ptr,
            id: NEXT_DICT_ID.fetch_add(1, Ordering::Relaxed),
        })
    }
}

impl Drop for CDict {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createCDict` 分配且由本实例独占释放权。
        unsafe {
            sys::ZSTD_freeCDict(self.ptr.as_ptr());
        }
    }
}

/// 预消化只读解压字典，熵表常驻内存并可跨线程并发共享给多个 `DCtx` 零拷贝引用。
pub struct DDict {
    ptr: NonNull<sys::ZSTD_DDict>,
    id: u64,
}

// SAFETY: `zstd.h` 明确契约 `ZSTD_DDict` 构造后完全只读，可被多个线程的 `ZSTD_DCtx` 并发只读引用。
unsafe impl Send for DDict {}
// SAFETY: 同上，`ZSTD_DDict` 在并发引用期间不发生任何内部可变写。
unsafe impl Sync for DDict {}

impl DDict {
    pub fn new(dict: &[u8]) -> Result<Self, ZstdError> {
        // SAFETY: `dict` 在调用期间有效可读；`ZSTD_createDDict` 会拷贝/消化字典内容，不保留输入切片借用。
        let ptr = unsafe { sys::ZSTD_createDDict(dict.as_ptr().cast(), dict.len()) };
        let ptr = NonNull::new(ptr).ok_or(ZstdError {
            message: "failed to allocate ZSTD_DDict",
        })?;
        Ok(Self {
            ptr,
            id: NEXT_DICT_ID.fetch_add(1, Ordering::Relaxed),
        })
    }
}

impl Drop for DDict {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createDDict` 分配且由本实例独占释放权。
        unsafe {
            sys::ZSTD_freeDDict(self.ptr.as_ptr());
        }
    }
}

struct LocalCCtx {
    ptr: NonNull<sys::ZSTD_CCtx>,
    last_dict_id: u64,
}

impl LocalCCtx {
    fn new() -> Result<Self, ZstdError> {
        // SAFETY: `ZSTD_createCCtx` 无前置条件，返回新分配上下文或空指针。
        let ptr = NonNull::new(unsafe { sys::ZSTD_createCCtx() }).ok_or(ZstdError {
            message: "failed to allocate ZSTD_CCtx",
        })?;
        let ctx = Self {
            ptr,
            last_dict_id: 0,
        };
        // 小块信封已自带 XXH3-128、raw_len 与静态字典指纹，关闭魔数/长度/校验/字典 ID 以省掉 12B 帧头。
        let params = [
            (
                sys::ZSTD_PARAM_C_FORMAT,
                sys::ZSTD_f_zstd1_magicless as c_int,
            ),
            (sys::ZSTD_c_contentSizeFlag, 0),
            (sys::ZSTD_c_checksumFlag, 0),
            (sys::ZSTD_c_dictIDFlag, 0),
        ];
        for (param, value) in params {
            // SAFETY: `ctx.ptr` 为有效独占 `ZSTD_CCtx`，参数枚举来自 `zstd.h`。
            check(unsafe { sys::ZSTD_CCtx_setParameter(ctx.ptr.as_ptr(), param, value) })?;
        }
        Ok(ctx)
    }

    fn compress(&mut self, dict: &CDict, src: &[u8]) -> Result<Vec<u8>, ZstdError> {
        if self.last_dict_id != dict.id {
            // SAFETY: `self.ptr` 独占有效，`dict.ptr` 在本次调用期间存活；若下次更换字典会先覆写引用。
            check(unsafe { sys::ZSTD_CCtx_refCDict(self.ptr.as_ptr(), dict.ptr.as_ptr()) })?;
            self.last_dict_id = dict.id;
        }
        // SAFETY: `ZSTD_compressBound` 为纯计算函数。
        let bound = unsafe { sys::ZSTD_compressBound(src.len()) };
        let mut out = Vec::<u8>::with_capacity(bound);
        // SAFETY: `out` 拥有 `bound` 字节可写容量，`src` 有效可读 `src.len()` 字节，
        // `self.ptr` 为线程独占 `ZSTD_CCtx` 且当前引用的 `dict` 存活至本调用返回。
        let res = unsafe {
            sys::ZSTD_compress2(
                self.ptr.as_ptr(),
                out.as_mut_ptr().cast(),
                bound,
                src.as_ptr().cast(),
                src.len(),
            )
        };
        match check(res) {
            Ok(written) => {
                // SAFETY: `ZSTD_compress2` 保证成功时已写入 `0..written` 且 `written <= bound`。
                unsafe { out.set_len(written) };
                Ok(out)
            }
            Err(error) => {
                // SAFETY: 压缩出错后仅重置会话状态，保留已配置的参数。
                unsafe {
                    sys::ZSTD_CCtx_reset(self.ptr.as_ptr(), sys::ZSTD_reset_session_only);
                }
                Err(error)
            }
        }
    }
}

impl Drop for LocalCCtx {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createCCtx` 分配且仅被本线程持有，释放时不解引用外部 `CDict`。
        unsafe {
            sys::ZSTD_freeCCtx(self.ptr.as_ptr());
        }
    }
}

struct LocalDCtx {
    ptr: NonNull<sys::ZSTD_DCtx>,
    last_dict_id: u64,
}

impl LocalDCtx {
    fn new() -> Result<Self, ZstdError> {
        // SAFETY: `ZSTD_createDCtx` 无前置条件，返回新分配上下文或空指针。
        let ptr = NonNull::new(unsafe { sys::ZSTD_createDCtx() }).ok_or(ZstdError {
            message: "failed to allocate ZSTD_DCtx",
        })?;
        let ctx = Self {
            ptr,
            last_dict_id: 0,
        };
        // SAFETY: `ctx.ptr` 为有效独占 `ZSTD_DCtx`，配置无魔数帧格式以匹配压缩端。
        check(unsafe {
            sys::ZSTD_DCtx_setParameter(
                ctx.ptr.as_ptr(),
                sys::ZSTD_PARAM_D_FORMAT,
                sys::ZSTD_f_zstd1_magicless as c_int,
            )
        })?;
        Ok(ctx)
    }

    fn decompress(
        &mut self,
        dict: &DDict,
        src: &[u8],
        expected_len: usize,
    ) -> Result<Vec<u8>, ZstdError> {
        if self.last_dict_id != dict.id {
            // SAFETY: `self.ptr` 独占有效，`dict.ptr` 在本次调用期间存活；按单调 `id` 避免复用地址误命中。
            check(unsafe { sys::ZSTD_DCtx_refDDict(self.ptr.as_ptr(), dict.ptr.as_ptr()) })?;
            self.last_dict_id = dict.id;
        }
        let mut out = Vec::<u8>::with_capacity(expected_len);
        // SAFETY: `out` 拥有 `expected_len` 字节可写容量，`src` 有效可读 `src.len()` 字节，
        // `self.ptr` 为线程独占 `ZSTD_DCtx` 且当前引用的 `dict` 存活至本调用返回。
        let res = unsafe {
            sys::ZSTD_decompressDCtx(
                self.ptr.as_ptr(),
                out.as_mut_ptr().cast(),
                expected_len,
                src.as_ptr().cast(),
                src.len(),
            )
        };
        match check(res) {
            Ok(written) if written == expected_len => {
                // SAFETY: `ZSTD_decompressDCtx` 成功并精确写入了 `expected_len` 字节。
                unsafe { out.set_len(written) };
                Ok(out)
            }
            Ok(_) => Err(ZstdError {
                message: "decompressed length mismatch",
            }),
            Err(error) => {
                // SAFETY: 解压出错后重置会话状态，保留魔数格式与参数。
                unsafe {
                    sys::ZSTD_DCtx_reset(self.ptr.as_ptr(), sys::ZSTD_reset_session_only);
                }
                Err(error)
            }
        }
    }
}

impl Drop for LocalDCtx {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createDCtx` 分配且仅被本线程持有，释放时不解引用外部 `DDict`。
        unsafe {
            sys::ZSTD_freeDCtx(self.ptr.as_ptr());
        }
    }
}

thread_local! {
    static LOCAL_CCTX: RefCell<Option<LocalCCtx>> = const { RefCell::new(None) };
    static LOCAL_DCTX: RefCell<Option<LocalDCtx>> = const { RefCell::new(None) };
}

/// 使用线程局部复用的 `CCtx` 与只读 `CDict` 压缩单帧无魔数块。
pub fn compress_with_dict(dict: &CDict, src: &[u8]) -> Result<Vec<u8>, ZstdError> {
    LOCAL_CCTX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let ctx = match slot.as_mut() {
            Some(ctx) => ctx,
            None => slot.insert(LocalCCtx::new()?),
        };
        ctx.compress(dict, src)
    })
}

/// 使用线程局部复用的 `DCtx` 与只读 `DDict` 一次解压单帧无魔数块并校验精确长度。
pub fn decompress_with_dict(
    dict: &DDict,
    src: &[u8],
    expected_len: usize,
) -> Result<Vec<u8>, ZstdError> {
    LOCAL_DCTX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let ctx = match slot.as_mut() {
            Some(ctx) => ctx,
            None => slot.insert(LocalDCtx::new()?),
        };
        ctx.decompress(dict, src, expected_len)
    })
}

/// 离线宿主字典训练（仅 `dict-builder` 宿主特性启用，绝不进入 Android `libzstd.so`）。
#[cfg(feature = "dict-builder")]
pub fn train_dictionary(samples: &[&[u8]], capacity: usize) -> Result<Vec<u8>, ZstdError> {
    if samples.is_empty() || capacity == 0 {
        return Err(ZstdError {
            message: "empty samples or zero dictionary capacity",
        });
    }
    let total_len: usize = samples.iter().map(|s| s.len()).sum();
    let mut joined = Vec::with_capacity(total_len);
    let mut sizes = Vec::with_capacity(samples.len());
    for sample in samples {
        joined.extend_from_slice(sample);
        sizes.push(sample.len());
    }
    let mut dict = vec![0u8; capacity];
    // SAFETY: `dict` 可写 `capacity` 字节，`joined` 长度等于 `sizes` 之和，`sizes` 长度为 `samples.len()`。
    let res = unsafe {
        dict_sys::ZDICT_trainFromBuffer(
            dict.as_mut_ptr().cast(),
            dict.len(),
            joined.as_ptr().cast(),
            sizes.as_ptr(),
            sizes.len() as u32,
        )
    };
    // SAFETY: `ZDICT_isError` 为纯函数。
    if unsafe { dict_sys::ZDICT_isError(res) } != 0 {
        return Err(ZstdError::from_dict_code(res));
    }
    dict.truncate(res);
    Ok(dict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

    fn synthetic_dict() -> Vec<u8> {
        let mut dict = Vec::with_capacity(4096);
        for i in 0..256u32 {
            dict.extend_from_slice(&0xd503_201fu32.to_le_bytes());
            dict.extend_from_slice(&(0x9100_0000u32 | ((i & 0x3f) << 10)).to_le_bytes());
            dict.extend_from_slice(&0xf940_03e0u32.to_le_bytes());
            dict.extend_from_slice(&0xd65f_03c0u32.to_le_bytes());
        }
        dict
    }

    #[test]
    fn magicless_dict_round_trips_and_rejects_corruption() {
        let dict_bytes = synthetic_dict();
        let cdict = CDict::new(&dict_bytes, 3).unwrap();
        let ddict = DDict::new(&dict_bytes).unwrap();

        let mut payload = Vec::new();
        for i in 0..48u32 {
            payload.extend_from_slice(&0xd503_201fu32.to_le_bytes());
            payload.extend_from_slice(&(0x9100_0000u32 | ((i & 0x3f) << 10)).to_le_bytes());
            payload.extend_from_slice(&0xf940_03e0u32.to_le_bytes());
        }
        let compressed = compress_with_dict(&cdict, &payload).unwrap();
        assert!(!compressed.starts_with(&ZSTD_MAGIC));
        assert!(compressed.len() < payload.len() / 2);

        let restored = decompress_with_dict(&ddict, &compressed, payload.len()).unwrap();
        assert_eq!(restored, payload);

        // 错误预期长度、截断与反转字节必须返回错误，且不污染线程局部 DCtx。
        assert!(decompress_with_dict(&ddict, &compressed, payload.len() + 1).is_err());
        assert!(
            decompress_with_dict(&ddict, &compressed[..compressed.len() - 1], payload.len())
                .is_err()
        );
        let mut flipped = compressed.clone();
        flipped[0] ^= 0xff;
        assert!(decompress_with_dict(&ddict, &flipped, payload.len()).is_err());

        // 故障后同一线程上的正常解压必须继续成功。
        assert_eq!(
            decompress_with_dict(&ddict, &compressed, payload.len()).unwrap(),
            payload
        );
    }

    #[test]
    fn shared_dicts_are_safe_across_concurrent_threads() {
        let dict_bytes = synthetic_dict();
        let cdict = Arc::new(CDict::new(&dict_bytes, 3).unwrap());
        let ddict = Arc::new(DDict::new(&dict_bytes).unwrap());
        let handles: Vec<_> = (0..4)
            .map(|tid| {
                let c = Arc::clone(&cdict);
                let d = Arc::clone(&ddict);
                std::thread::spawn(move || {
                    for iter in 0..32u32 {
                        let mut sample = Vec::with_capacity(512);
                        for k in 0..64u32 {
                            sample.extend_from_slice(
                                &(0x9100_0000u32 | (((tid * 7 + iter + k) & 0x3f) << 10))
                                    .to_le_bytes(),
                            );
                            sample.extend_from_slice(&0xd503_201fu32.to_le_bytes());
                        }
                        let compressed = compress_with_dict(&c, &sample).unwrap();
                        let decoded = decompress_with_dict(&d, &compressed, sample.len()).unwrap();
                        assert_eq!(decoded, sample);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    }

    #[cfg(feature = "dict-builder")]
    #[test]
    fn dict_builder_trains_usable_dictionary() {
        let owned: Vec<Vec<u8>> = (0..128u32)
            .map(|i| {
                let mut buf = Vec::with_capacity(256);
                for j in 0..32u32 {
                    buf.extend_from_slice(&0xd503_201fu32.to_le_bytes());
                    buf.extend_from_slice(
                        &(0x9100_0000u32 | (((i + j) & 0x1f) << 10)).to_le_bytes(),
                    );
                }
                buf
            })
            .collect();
        let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
        let trained = train_dictionary(&refs, 4096).unwrap();
        assert!(!trained.is_empty());
        let cdict = CDict::new(&trained, 3).unwrap();
        let ddict = DDict::new(&trained).unwrap();
        let compressed = compress_with_dict(&cdict, &owned[0]).unwrap();
        assert_eq!(
            decompress_with_dict(&ddict, &compressed, owned[0].len()).unwrap(),
            owned[0]
        );
    }
}
