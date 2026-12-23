//! 标准 Zstandard 单帧（含魔数 `0xFD2FB528`、无字典）可复用压缩/解压上下文。

use std::{ffi::c_int, ptr::NonNull};

use crate::{ZstdError, check, sys};

/// 可跨线程迁移（`Send`）的标准 Zstd 单帧压缩上下文，每次压缩写入独立标准帧。
pub struct FrameCompressor {
    ptr: NonNull<sys::ZSTD_CCtx>,
}

// SAFETY: `FrameCompressor` 独占 `ZSTD_CCtx` 且不引用外部字典，所有操作均要求 `&mut self`。
unsafe impl Send for FrameCompressor {}

impl FrameCompressor {
    pub fn new(level: i32) -> Result<Self, ZstdError> {
        // SAFETY: `ZSTD_createCCtx` 无前置条件，返回新分配上下文或空指针。
        let ptr = NonNull::new(unsafe { sys::ZSTD_createCCtx() }).ok_or(ZstdError {
            message: "failed to allocate ZSTD_CCtx",
        })?;
        let ctx = Self { ptr };
        let params = [
            (sys::ZSTD_c_compressionLevel, level as c_int),
            (sys::ZSTD_c_contentSizeFlag, 1),
            (sys::ZSTD_c_checksumFlag, 0),
        ];
        for (param, value) in params {
            // SAFETY: `ctx.ptr` 为有效独占 `ZSTD_CCtx`，参数枚举来自 `zstd.h`。
            check(unsafe { sys::ZSTD_CCtx_setParameter(ctx.ptr.as_ptr(), param, value) })?;
        }
        Ok(ctx)
    }

    /// 将 `src` 压缩为单个标准 Zstd 帧并覆写到 `dst`（复用其底层容量）。
    pub fn compress_into(&mut self, src: &[u8], dst: &mut Vec<u8>) -> Result<(), ZstdError> {
        // SAFETY: `ZSTD_compressBound` 为纯计算函数。
        let bound = unsafe { sys::ZSTD_compressBound(src.len()) };
        dst.clear();
        dst.reserve(bound);
        // SAFETY: `dst` 拥有至少 `bound` 字节空闲可写容量，`src` 有效可读 `src.len()` 字节，
        // `self.ptr` 为本实例独占的 `ZSTD_CCtx`。
        let res = unsafe {
            sys::ZSTD_compress2(
                self.ptr.as_ptr(),
                dst.as_mut_ptr().cast(),
                bound,
                src.as_ptr().cast(),
                src.len(),
            )
        };
        match check(res) {
            Ok(written) => {
                // SAFETY: `ZSTD_compress2` 保证成功时已写入 `0..written` 且 `written <= bound`。
                unsafe { dst.set_len(written) };
                Ok(())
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

impl Drop for FrameCompressor {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createCCtx` 分配且由本实例独占释放权。
        unsafe {
            sys::ZSTD_freeCCtx(self.ptr.as_ptr());
        }
    }
}

/// 可跨线程迁移（`Send`）的标准 Zstd 单帧解压上下文（默认 `ZSTD_f_zstd1` 格式）。
pub struct FrameDecompressor {
    ptr: NonNull<sys::ZSTD_DCtx>,
}

// SAFETY: `FrameDecompressor` 独占 `ZSTD_DCtx` 且不引用外部字典，所有操作均要求 `&mut self`。
unsafe impl Send for FrameDecompressor {}

impl FrameDecompressor {
    pub fn new() -> Result<Self, ZstdError> {
        // SAFETY: `ZSTD_createDCtx` 无前置条件，返回新分配上下文或空指针。
        let ptr = NonNull::new(unsafe { sys::ZSTD_createDCtx() }).ok_or(ZstdError {
            message: "failed to allocate ZSTD_DCtx",
        })?;
        Ok(Self { ptr })
    }

    /// 解压单个标准 Zstd 帧到 `dst`（复用容量），并严格校验输出字节数等于 `expected_len`。
    pub fn decompress_exact(
        &mut self,
        src: &[u8],
        dst: &mut Vec<u8>,
        expected_len: usize,
    ) -> Result<(), ZstdError> {
        dst.clear();
        dst.reserve(expected_len);
        // SAFETY: `dst` 拥有至少 `expected_len` 字节空闲可写容量，`src` 有效可读 `src.len()` 字节，
        // `self.ptr` 为本实例独占的 `ZSTD_DCtx`。
        let res = unsafe {
            sys::ZSTD_decompressDCtx(
                self.ptr.as_ptr(),
                dst.as_mut_ptr().cast(),
                expected_len,
                src.as_ptr().cast(),
                src.len(),
            )
        };
        match check(res) {
            Ok(written) if written == expected_len => {
                // SAFETY: `ZSTD_decompressDCtx` 成功并精确写入了 `0..written`。
                unsafe { dst.set_len(written) };
                Ok(())
            }
            Ok(_) => {
                // SAFETY: 长度不符视为异常帧，重置会话状态防止影响后续帧解压。
                unsafe {
                    sys::ZSTD_DCtx_reset(self.ptr.as_ptr(), sys::ZSTD_reset_session_only);
                }
                Err(ZstdError {
                    message: "decompressed frame length mismatch",
                })
            }
            Err(error) => {
                // SAFETY: 解压出错后重置会话状态，保留默认参数。
                unsafe {
                    sys::ZSTD_DCtx_reset(self.ptr.as_ptr(), sys::ZSTD_reset_session_only);
                }
                Err(error)
            }
        }
    }
}

impl Drop for FrameDecompressor {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createDCtx` 分配且由本实例独占释放权。
        unsafe {
            sys::ZSTD_freeDCtx(self.ptr.as_ptr());
        }
    }
}
