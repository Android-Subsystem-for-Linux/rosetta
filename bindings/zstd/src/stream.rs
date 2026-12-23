//! 标准 Zstandard 流式解压上下文与 `std::io::Read` 适配器（支持 `--long` 窗口上限控制）。

use std::{
    ffi::c_int,
    io::{self, Read},
    ptr::NonNull,
};

use crate::{ZstdError, check, sys};

/// 可跨线程迁移（`Send`）的标准 Zstd 流式解压上下文，支持单帧与串联多帧及 `--long` 窗口。
pub struct StreamDecompressor {
    ptr: NonNull<sys::ZSTD_DCtx>,
}

// SAFETY: `StreamDecompressor` 独占 `ZSTD_DCtx` 且不引用外部字典，所有操作均要求 `&mut self`。
unsafe impl Send for StreamDecompressor {}

impl StreamDecompressor {
    /// 创建流式解压上下文，并通过 `ZSTD_d_windowLogMax` 限制最大允许的解压窗口（`2^max_window_log` 字节）。
    pub fn new(max_window_log: u32) -> Result<Self, ZstdError> {
        if !(10..=30).contains(&max_window_log) {
            return Err(ZstdError {
                message: "window_log out of valid range (10..=30)",
            });
        }
        // SAFETY: `ZSTD_createDCtx` 无前置条件，返回新分配上下文或空指针。
        let ptr = NonNull::new(unsafe { sys::ZSTD_createDCtx() }).ok_or(ZstdError {
            message: "failed to allocate ZSTD_DCtx",
        })?;
        let ctx = Self { ptr };
        // SAFETY: `ctx.ptr` 为有效独占 `ZSTD_DCtx`，`ZSTD_d_windowLogMax` 为标准参数。
        check(unsafe {
            sys::ZSTD_DCtx_setParameter(
                ctx.ptr.as_ptr(),
                sys::ZSTD_d_windowLogMax,
                max_window_log as c_int,
            )
        })?;
        Ok(ctx)
    }

    pub fn recommended_in_size() -> usize {
        // SAFETY: `ZSTD_DStreamInSize` 为纯常量查询函数。
        unsafe { sys::ZSTD_DStreamInSize() }
    }

    /// 推进一步流式解压，返回 `(consumed_in, produced_out, frame_finished)`。
    pub fn decompress_step(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(usize, usize, bool), ZstdError> {
        let mut in_buf = sys::ZSTD_inBuffer {
            src: input.as_ptr().cast(),
            size: input.len(),
            pos: 0,
        };
        let mut out_buf = sys::ZSTD_outBuffer {
            dst: output.as_mut_ptr().cast(),
            size: output.len(),
            pos: 0,
        };
        // SAFETY: `self.ptr` 为独占有效 `ZSTD_DCtx`，`in_buf` 与 `out_buf` 指向有效读写切片。
        let res =
            unsafe { sys::ZSTD_decompressStream(self.ptr.as_ptr(), &mut out_buf, &mut in_buf) };
        match check(res) {
            Ok(hint) => Ok((in_buf.pos, out_buf.pos, hint == 0)),
            Err(err) => {
                self.reset();
                Err(err)
            }
        }
    }

    pub fn reset(&mut self) {
        // SAFETY: 重置会话状态并保留已配置的 `ZSTD_d_windowLogMax` 参数。
        unsafe {
            sys::ZSTD_DCtx_reset(self.ptr.as_ptr(), sys::ZSTD_reset_session_only);
        }
    }
}

impl Drop for StreamDecompressor {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 由 `ZSTD_createDCtx` 分配且由本实例独占释放权。
        unsafe {
            sys::ZSTD_freeDCtx(self.ptr.as_ptr());
        }
    }
}

/// 将任意 `std::io::Read` 包装为标准（含 `--long` 窗口上限）Zstd 流式解压器。
pub struct StreamReader<R> {
    inner: R,
    decompressor: StreamDecompressor,
    in_buf: Vec<u8>,
    in_pos: usize,
    in_len: usize,
    eof: bool,
    saw_any_input: bool,
    frame_done: bool,
    failed: bool,
}

impl<R: Read> StreamReader<R> {
    pub fn new(inner: R, max_window_log: u32) -> Result<Self, ZstdError> {
        let decompressor = StreamDecompressor::new(max_window_log)?;
        let cap = StreamDecompressor::recommended_in_size().max(64 * 1024);
        Ok(Self {
            inner,
            decompressor,
            in_buf: vec![0u8; cap],
            in_pos: 0,
            in_len: 0,
            eof: false,
            saw_any_input: false,
            frame_done: false,
            failed: false,
        })
    }
}

impl<R: Read> Read for StreamReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd stream previously failed",
            ));
        }
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.in_pos < self.in_len {
                let (consumed, produced, done) = match self
                    .decompressor
                    .decompress_step(&self.in_buf[self.in_pos..self.in_len], out)
                {
                    Ok(step) => step,
                    Err(err) => {
                        self.failed = true;
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("zstd decompress: {err}"),
                        ));
                    }
                };
                self.in_pos += consumed;
                self.frame_done = done;
                if produced > 0 {
                    return Ok(produced);
                }
                if consumed == 0 {
                    self.failed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zstd stream made no progress",
                    ));
                }
                continue;
            }

            if !self.eof {
                let n = self.inner.read(&mut self.in_buf)?;
                if n > 0 {
                    self.in_pos = 0;
                    self.in_len = n;
                    self.saw_any_input = true;
                    continue;
                }
                self.eof = true;
            }

            if !self.saw_any_input {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "empty zstd stream",
                ));
            }
            if self.frame_done {
                return Ok(0);
            }
            let (_, produced, done) = match self.decompressor.decompress_step(&[], out) {
                Ok(step) => step,
                Err(err) => {
                    self.failed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("zstd drain: {err}"),
                    ));
                }
            };
            self.frame_done = done;
            if produced > 0 {
                return Ok(produced);
            }
            if done {
                return Ok(0);
            }
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated zstd stream",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use crate::FrameCompressor;

    use super::*;

    fn decompress_all(compressed: &[u8], max_window_log: u32) -> io::Result<Vec<u8>> {
        let mut reader = StreamReader::new(compressed, max_window_log)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        let mut out = Vec::new();
        reader.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn streaming_decompressor_handles_long25_window_and_enforces_limit() {
        let zstd_cli = std::env::var("ZSTD_CLI").expect("ZSTD_CLI env set by Bazel");
        // Build a 10 MiB payload with repeating 2 MiB pattern separated by 8 MiB so --long=25
        // actually emits a windowLog > 20 frame.
        let mut raw = vec![0u8; 10 * 1024 * 1024];
        for (idx, b) in raw.iter_mut().enumerate() {
            let block = idx / (1024 * 1024);
            let inner = idx % (1024 * 1024);
            *b = if block == 0 || block == 9 {
                ((inner.wrapping_mul(31) ^ (inner >> 7)) & 0xff) as u8
            } else {
                ((idx.wrapping_mul(17) ^ (idx >> 11)) & 0xff) as u8
            };
        }

        let mut child = Command::new(&zstd_cli)
            .args(["-3", "--long=25", "-c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn zstd_cli");
        let mut stdin = child.stdin.take().unwrap();
        let raw_clone = raw.clone();
        let writer = std::thread::spawn(move || {
            stdin.write_all(&raw_clone).unwrap();
        });
        let output = child.wait_with_output().expect("wait zstd_cli");
        writer.join().unwrap();
        assert!(
            output.status.success(),
            "zstd_cli failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let compressed = output.stdout;

        // Window limit 25 (32 MiB) succeeds and matches byte-for-byte.
        let restored = decompress_all(&compressed, 25).expect("decompress --long=25");
        assert_eq!(restored, raw);

        // Smaller window limit (20 = 1 MiB) rejects the --long=25 frame cleanly.
        assert!(decompress_all(&compressed, 20).is_err());

        // Truncated and empty streams fail cleanly.
        assert!(decompress_all(&compressed[..compressed.len() / 2], 25).is_err());
        assert!(decompress_all(&[], 25).is_err());
    }

    #[test]
    fn stream_reader_handles_concatenated_frames_1byte_reads_and_latches_errors() {
        let mut comp = FrameCompressor::new(3).unwrap();
        let mut frame1 = Vec::new();
        let mut frame2 = Vec::new();
        comp.compress_into(b"hello-", &mut frame1).unwrap();
        comp.compress_into(b"world!", &mut frame2).unwrap();
        let mut concat = frame1.clone();
        concat.extend_from_slice(&frame2);

        let mut reader = StreamReader::new(concat.as_slice(), 20).unwrap();
        let mut out = Vec::new();
        let mut one = [0u8; 1];
        loop {
            let n = reader.read(&mut one).unwrap();
            if n == 0 {
                break;
            }
            out.push(one[0]);
        }
        assert_eq!(out, b"hello-world!");

        // Corrupt frame latches failure across subsequent read() calls.
        let mut bad = frame1;
        bad[0] ^= 0xff;
        let mut bad_reader = StreamReader::new(bad.as_slice(), 20).unwrap();
        let mut buf = [0u8; 16];
        assert!(bad_reader.read(&mut buf).is_err());
        assert!(bad_reader.read(&mut buf).is_err());
    }
}
