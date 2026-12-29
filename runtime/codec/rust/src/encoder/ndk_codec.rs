//! Safe Rust wrapper over Android NDK API 29 `AMediaCodec` and `AMediaFormat` for hardware video
//! encoding with `AMediaCodec_setAsyncNotifyCallback` and anti-Drop-UAF callback registry.
//!
//! All `AMediaFormat` keys use literal C strings (never `AMEDIAFORMAT_KEY_*` globals) to maintain
//! strict NDK API 29 ELF symbol audit compatibility.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use asl_foundation::sync::MutexUnpoisonExt;
use log::warn;
use ndk_sys::{
    AMEDIACODEC_CONFIGURE_FLAG_ENCODE, AMediaCodec, AMediaCodec_configure,
    AMediaCodec_createCodecByName, AMediaCodec_createInputSurface, AMediaCodec_delete,
    AMediaCodec_flush, AMediaCodec_getOutputBuffer, AMediaCodec_releaseOutputBuffer,
    AMediaCodec_setAsyncNotifyCallback, AMediaCodec_setParameters,
    AMediaCodec_signalEndOfInputStream, AMediaCodec_start, AMediaCodec_stop, AMediaCodecBufferInfo,
    AMediaCodecOnAsyncNotifyCallback, AMediaFormat, AMediaFormat_delete, AMediaFormat_new,
    AMediaFormat_setInt32, AMediaFormat_setString, ANativeWindow, media_status_t,
};
use tokio::sync::mpsc;

use crate::encoder::format::{COLOR_FORMAT_SURFACE, map_profile_level, tuned_operating_rate};
use crate::protocol::NativeVideoCodec;

/// Asynchronous notification pushed from `libmediandk`'s internal callback thread without blocking.
#[derive(Debug)]
pub enum EncoderCallbackEvent {
    OutputAvailable {
        index: i32,
        offset: i32,
        size: i32,
        pts_us: i64,
        flags: u32,
    },
    FormatChanged,
    Error {
        status: i32,
        action_code: i32,
        detail: String,
    },
}

type CallbackMap = HashMap<usize, mpsc::UnboundedSender<EncoderCallbackEvent>>;

fn callback_registry() -> &'static Mutex<CallbackMap> {
    static REGISTRY: OnceLock<Mutex<CallbackMap>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_callback_id() -> usize {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// No-op input callback for Surface-input encoders (avoids null function pointer quirks on OEM HALs).
unsafe extern "C" fn on_async_input_noop(
    _codec: *mut AMediaCodec,
    _userdata: *mut c_void,
    _index: i32,
) {
}

/// Non-blocking output-ready callback trampoline pushing buffer metadata into the registered channel.
unsafe extern "C" fn on_async_output_available(
    _codec: *mut AMediaCodec,
    userdata: *mut c_void,
    index: i32,
    buffer_info: *mut AMediaCodecBufferInfo,
) {
    let key = userdata as usize;
    if key == 0 || buffer_info.is_null() {
        return;
    }
    // SAFETY: `libmediandk` passes a valid `AMediaCodecBufferInfo*` for the callback duration.
    let info = unsafe { *buffer_info };
    if let Some(tx) = callback_registry().lock_unpoison().get(&key).cloned() {
        let _ = tx.send(EncoderCallbackEvent::OutputAvailable {
            index,
            offset: info.offset,
            size: info.size,
            pts_us: info.presentationTimeUs,
            flags: info.flags,
        });
    }
}

/// Non-blocking format-changed callback trampoline.
unsafe extern "C" fn on_async_format_changed(
    _codec: *mut AMediaCodec,
    userdata: *mut c_void,
    _format: *mut AMediaFormat,
) {
    let key = userdata as usize;
    if key == 0 {
        return;
    }
    if let Some(tx) = callback_registry().lock_unpoison().get(&key).cloned() {
        let _ = tx.send(EncoderCallbackEvent::FormatChanged);
    }
}

/// Non-blocking async error callback trampoline.
unsafe extern "C" fn on_async_error(
    _codec: *mut AMediaCodec,
    userdata: *mut c_void,
    error: media_status_t,
    action_code: i32,
    detail: *const std::ffi::c_char,
) {
    let key = userdata as usize;
    if key == 0 {
        return;
    }
    let detail_str = if detail.is_null() {
        String::new()
    } else {
        // SAFETY: `libmediandk` guarantees `detail` is a NUL-terminated C string when non-null.
        unsafe { CStr::from_ptr(detail) }
            .to_string_lossy()
            .into_owned()
    };
    if let Some(tx) = callback_registry().lock_unpoison().get(&key).cloned() {
        let _ = tx.send(EncoderCallbackEvent::Error {
            status: error.0,
            action_code,
            detail: detail_str,
        });
    }
}

/// RAII wrapper over `AMediaFormat*`.
pub struct OwnedMediaFormat {
    ptr: NonNull<AMediaFormat>,
}

impl OwnedMediaFormat {
    pub fn new() -> Result<Self, String> {
        // SAFETY: `AMediaFormat_new` takes no arguments and returns a newly allocated format or null.
        let raw = unsafe { AMediaFormat_new() };
        let ptr = NonNull::new(raw).ok_or_else(|| "AMediaFormat_new returned null".to_owned())?;
        Ok(Self { ptr })
    }

    pub fn set_string(&mut self, key: &CStr, value: &CStr) {
        // SAFETY: `self.ptr` is live and both C strings are NUL-terminated.
        unsafe { AMediaFormat_setString(self.ptr.as_ptr(), key.as_ptr(), value.as_ptr()) };
    }

    pub fn set_i32(&mut self, key: &CStr, value: i32) {
        // SAFETY: `self.ptr` is live and `key` is NUL-terminated.
        unsafe { AMediaFormat_setInt32(self.ptr.as_ptr(), key.as_ptr(), value) };
    }

    pub fn as_ptr(&self) -> *const AMediaFormat {
        self.ptr.as_ptr().cast_const()
    }
}

impl Drop for OwnedMediaFormat {
    fn drop(&mut self) {
        // SAFETY: Sole owner releasing `AMediaFormat*` once.
        unsafe {
            let _ = AMediaFormat_delete(self.ptr.as_ptr());
        }
    }
}

/// Parameters for configuring an Android NDK hardware video encoder.
pub struct EncoderCreateConfig<'a> {
    pub codec_name: &'a str,
    pub codec: NativeVideoCodec,
    pub width: u32,
    pub height: u32,
    pub bitrate: i32,
    pub bitrate_mode: i32,
    pub fps: u32,
    pub max_fps: u32,
    pub i_frame_interval_secs: i32,
    pub profile: u32,
    pub level: u32,
    pub color_standard: u32,
    pub color_transfer: u32,
    pub color_range: u32,
}

/// RAII wrapper over a started Surface-input `AMediaCodec*` encoder.
pub struct OwnedMediaCodec {
    codec: NonNull<AMediaCodec>,
    cb_id: usize,
    started: bool,
}

// SAFETY: Android `AMediaCodec` methods are internally synchronized; lifecycle stop/delete runs
// once in `Drop` after all worker threads have released their references.
unsafe impl Send for OwnedMediaCodec {}
// SAFETY: Shared references only call thread-safe NDK `AMediaCodec_*` entry points.
unsafe impl Sync for OwnedMediaCodec {}

impl OwnedMediaCodec {
    /// Creates, configures (with tuned-then-plain fallback), attaches its input `ANativeWindow`,
    /// and starts the hardware encoder. Returns `(codec, owned_input_window, event_rx)`.
    ///
    /// Caller owns `ANativeWindow` and MUST release it via `ANativeWindow_release` AFTER
    /// destroying the `EGLSurface` and AFTER dropping this `OwnedMediaCodec`.
    pub fn create_and_start(
        cfg: &EncoderCreateConfig<'_>,
    ) -> Result<
        (
            Self,
            NonNull<ANativeWindow>,
            mpsc::UnboundedReceiver<EncoderCallbackEvent>,
        ),
        String,
    > {
        let c_name = CString::new(cfg.codec_name)
            .map_err(|_| format!("codec name contains NUL: {}", cfg.codec_name))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let cb_id = next_callback_id();
        callback_registry().lock_unpoison().insert(cb_id, tx);

        let codec = match configure_with_fallback(&c_name, cfg, cb_id) {
            Ok(c) => c,
            Err(err) => {
                callback_registry().lock_unpoison().remove(&cb_id);
                return Err(err);
            }
        };

        let mut raw_window: *mut ANativeWindow = null_mut();
        // SAFETY: `codec` is configured in encode mode with `COLOR_FormatSurface`.
        let surf_rc = unsafe { AMediaCodec_createInputSurface(codec.as_ptr(), &mut raw_window) };
        let Some(window) =
            NonNull::new(raw_window).filter(|_| surf_rc == media_status_t::AMEDIA_OK)
        else {
            callback_registry().lock_unpoison().remove(&cb_id);
            // SAFETY: Deleting configured-but-unstarted codec on input surface creation failure.
            unsafe {
                let _ = AMediaCodec_delete(codec.as_ptr());
            }
            return Err(format!(
                "AMediaCodec_createInputSurface({}) failed (rc={})",
                cfg.codec_name, surf_rc.0
            ));
        };

        // SAFETY: `codec` is configured with an active input surface.
        let start_rc = unsafe { AMediaCodec_start(codec.as_ptr()) };
        if start_rc != media_status_t::AMEDIA_OK {
            callback_registry().lock_unpoison().remove(&cb_id);
            // SAFETY: Deleting failed codec before releasing the acquired input `ANativeWindow`.
            unsafe {
                let _ = AMediaCodec_delete(codec.as_ptr());
                ndk_sys::ANativeWindow_release(window.as_ptr());
            }
            return Err(format!(
                "AMediaCodec_start({}) failed (rc={})",
                cfg.codec_name, start_rc.0
            ));
        }

        Ok((
            Self {
                codec,
                cb_id,
                started: true,
            },
            window,
            rx,
        ))
    }

    /// Invokes `f` with a read-only slice covering `[offset..offset+size]` of output buffer `index`.
    pub fn with_output_buffer<R>(
        &self,
        index: i32,
        offset: i32,
        size: i32,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, String> {
        if index < 0 || offset < 0 || size < 0 {
            return Err(format!(
                "invalid output buffer bounds idx={index} off={offset} size={size}"
            ));
        }
        let mut cap: usize = 0;
        // SAFETY: `self.codec` is live and `cap` is valid stack output storage.
        let ptr =
            unsafe { AMediaCodec_getOutputBuffer(self.codec.as_ptr(), index as usize, &mut cap) };
        if ptr.is_null() {
            return Err(format!(
                "AMediaCodec_getOutputBuffer(idx={index}) returned null"
            ));
        }
        let start = offset as usize;
        let len = size as usize;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= cap)
            .ok_or_else(|| format!("output buffer range {start}..+{len} exceeds cap {cap}"))?;
        // SAFETY: `ptr` references `cap` valid bytes owned by the output buffer until released.
        let slice = unsafe { std::slice::from_raw_parts(ptr.add(start), end - start) };
        Ok(f(slice))
    }

    pub fn release_output_buffer(&self, index: i32) {
        if index < 0 {
            return;
        }
        // SAFETY: `self.codec` is live and `index >= 0`.
        let rc =
            unsafe { AMediaCodec_releaseOutputBuffer(self.codec.as_ptr(), index as usize, false) };
        if rc != media_status_t::AMEDIA_OK {
            warn!(
                "AMediaCodec_releaseOutputBuffer(idx={index}) failed (rc={})",
                rc.0
            );
        }
    }

    pub fn set_parameters(
        &self,
        bitrate: Option<i32>,
        request_sync: bool,
        operating_rate: Option<i32>,
    ) -> Result<(), String> {
        if bitrate.is_none() && !request_sync && operating_rate.is_none() {
            return Ok(());
        }
        let mut fmt = OwnedMediaFormat::new()?;
        if let Some(br) = bitrate {
            fmt.set_i32(c"video-bitrate", br);
        }
        if request_sync {
            // Android MediaCodec PARAMETER_KEY_REQUEST_SYNC_FRAME ("request-sync") takes value 0.
            fmt.set_i32(c"request-sync", 0);
        }
        if let Some(op_rate) = operating_rate {
            fmt.set_i32(c"operating-rate", op_rate);
        }
        // SAFETY: `self.codec` and `fmt` are live.
        let rc = unsafe { AMediaCodec_setParameters(self.codec.as_ptr(), fmt.as_ptr()) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!("AMediaCodec_setParameters failed (rc={})", rc.0));
        }
        Ok(())
    }

    pub fn signal_end_of_input_stream(&self) -> Result<(), String> {
        // SAFETY: `self.codec` is a live Surface-input encoder.
        let rc = unsafe { AMediaCodec_signalEndOfInputStream(self.codec.as_ptr()) };
        if rc != media_status_t::AMEDIA_OK {
            return Err(format!(
                "AMediaCodec_signalEndOfInputStream failed (rc={})",
                rc.0
            ));
        }
        Ok(())
    }

    /// Flushes the async `AMediaCodec` without restarting callbacks yet, so the caller can drain
    /// stale pre-flush callbacks before calling [`Self::start_after_flush`].
    pub fn flush(&self) -> Result<(), String> {
        // SAFETY: `self.codec` is live and caller paused concurrent input/output access.
        let flush_rc = unsafe { AMediaCodec_flush(self.codec.as_ptr()) };
        if flush_rc != media_status_t::AMEDIA_OK {
            return Err(format!("AMediaCodec_flush failed (rc={})", flush_rc.0));
        }
        Ok(())
    }

    /// Resumes async `AMediaCodec` callbacks after [`Self::flush`].
    pub fn start_after_flush(&self) -> Result<(), String> {
        // Async NDK AMediaCodec requires start() after flush() to resume callbacks.
        // SAFETY: `self.codec` is freshly flushed.
        let start_rc = unsafe { AMediaCodec_start(self.codec.as_ptr()) };
        if start_rc != media_status_t::AMEDIA_OK {
            return Err(format!(
                "AMediaCodec_start(post-flush) failed (rc={})",
                start_rc.0
            ));
        }
        Ok(())
    }
}

impl Drop for OwnedMediaCodec {
    fn drop(&mut self) {
        callback_registry().lock_unpoison().remove(&self.cb_id);
        // SAFETY: Final owner stopping and deleting `self.codec` while its input surface is still
        // alive (released by GL worker after this `Drop` completes).
        unsafe {
            if self.started {
                let _ = AMediaCodec_stop(self.codec.as_ptr());
            }
            let _ = AMediaCodec_delete(self.codec.as_ptr());
        }
    }
}

fn configure_with_fallback(
    codec_name: &CStr,
    cfg: &EncoderCreateConfig<'_>,
    cb_id: usize,
) -> Result<NonNull<AMediaCodec>, String> {
    let tuned = build_format(cfg, true)?;
    match create_and_configure_once(codec_name, &tuned, cb_id) {
        Ok(codec) => Ok(codec),
        Err(err) => {
            warn!(
                "Tuned AMediaCodec configure({}, {}x{}) rejected ({err}); retrying plain format",
                cfg.codec_name, cfg.width, cfg.height
            );
            let plain = build_format(cfg, false)?;
            create_and_configure_once(codec_name, &plain, cb_id)
        }
    }
}

fn create_and_configure_once(
    codec_name: &CStr,
    fmt: &OwnedMediaFormat,
    cb_id: usize,
) -> Result<NonNull<AMediaCodec>, String> {
    // SAFETY: `codec_name` is a valid NUL-terminated C string.
    let raw = unsafe { AMediaCodec_createCodecByName(codec_name.as_ptr()) };
    let codec = NonNull::new(raw).ok_or_else(|| {
        format!(
            "AMediaCodec_createCodecByName({}) returned null",
            codec_name.to_string_lossy()
        )
    })?;

    let callbacks = AMediaCodecOnAsyncNotifyCallback {
        onAsyncInputAvailable: Some(on_async_input_noop),
        onAsyncOutputAvailable: Some(on_async_output_available),
        onAsyncFormatChanged: Some(on_async_format_changed),
        onAsyncError: Some(on_async_error),
    };
    // SAFETY: `codec` is freshly created and `cb_id` is registered in `callback_registry()`.
    let cb_rc = unsafe {
        AMediaCodec_setAsyncNotifyCallback(codec.as_ptr(), callbacks, cb_id as *mut c_void)
    };
    if cb_rc != media_status_t::AMEDIA_OK {
        // SAFETY: Deleting freshly created codec on callback registration failure.
        unsafe {
            let _ = AMediaCodec_delete(codec.as_ptr());
        }
        return Err(format!(
            "AMediaCodec_setAsyncNotifyCallback failed (rc={})",
            cb_rc.0
        ));
    }

    // SAFETY: `codec` and `fmt` are live; Surface-input encoders pass null surface to configure.
    let cfg_rc = unsafe {
        AMediaCodec_configure(
            codec.as_ptr(),
            fmt.as_ptr(),
            null_mut(),
            null_mut(),
            AMEDIACODEC_CONFIGURE_FLAG_ENCODE as u32,
        )
    };
    if cfg_rc != media_status_t::AMEDIA_OK {
        // SAFETY: Deleting codec on configure failure before optional plain retry.
        unsafe {
            let _ = AMediaCodec_delete(codec.as_ptr());
        }
        return Err(format!("AMediaCodec_configure failed (rc={})", cfg_rc.0));
    }
    Ok(codec)
}

fn build_format(cfg: &EncoderCreateConfig<'_>, tuned: bool) -> Result<OwnedMediaFormat, String> {
    let mime = match cfg.codec {
        NativeVideoCodec::H264 => c"video/avc",
        NativeVideoCodec::Hevc => c"video/hevc",
        other => return Err(format!("unsupported encoder codec {other:?}")),
    };
    let mut fmt = OwnedMediaFormat::new()?;
    fmt.set_string(c"mime", mime);
    fmt.set_i32(c"width", cfg.width as i32);
    fmt.set_i32(c"height", cfg.height as i32);
    fmt.set_i32(c"color-format", COLOR_FORMAT_SURFACE);
    fmt.set_i32(c"bitrate", cfg.bitrate);
    fmt.set_i32(c"frame-rate", cfg.fps as i32);
    fmt.set_i32(c"i-frame-interval", cfg.i_frame_interval_secs);
    fmt.set_i32(c"bitrate-mode", cfg.bitrate_mode);

    if cfg.color_standard != 0 {
        fmt.set_i32(c"color-standard", cfg.color_standard as i32);
    }
    if cfg.color_transfer != 0 {
        fmt.set_i32(c"color-transfer", cfg.color_transfer as i32);
    }
    if cfg.color_range != 0 {
        fmt.set_i32(c"color-range", cfg.color_range as i32);
    }

    if tuned {
        // Non-realtime (best-effort) priority lets concurrent decode+encode share the VPU clock
        // without double-booking strict realtime MB/s admission budgets (e.g. QC2V4l2Codec -ENOMEM).
        fmt.set_i32(c"priority", 1);
        fmt.set_i32(
            c"operating-rate",
            tuned_operating_rate(cfg.fps, cfg.max_fps),
        );
        if let Some((profile, level)) = map_profile_level(cfg.codec, cfg.profile, cfg.level) {
            fmt.set_i32(c"profile", profile);
            fmt.set_i32(c"level", level);
        }
    }
    Ok(fmt)
}
