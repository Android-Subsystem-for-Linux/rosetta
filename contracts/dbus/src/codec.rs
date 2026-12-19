//! Canonical `dev.asl.Codec1` P2P D-Bus contract between Sentry `/dev/video32` (decoder) /
//! `/dev/video33` (encoder) and host `CodecTrade`.

#![expect(
    clippy::too_many_arguments,
    reason = "D-Bus method and signal signatures flatten wire fields per contract"
)]

use std::sync::Arc;

use zbus::{OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

pub const CODEC_OBJECT_PATH: &str = "/dev/asl/Codec";
pub const CODEC_INTERFACE_NAME: &str = "dev.asl.Codec1";

pub const CODEC_H264: u32 = 1;
pub const CODEC_HEVC: u32 = 2;
pub const CODEC_VP8: u32 = 3;
pub const CODEC_VP9: u32 = 4;
pub const CODEC_AV1: u32 = 5;

pub const PIXFMT_NV12: u32 = 1;
pub const PIXFMT_P010: u32 = 2;
pub const PIXFMT_NV12M: u32 = 3;
pub const PIXFMT_ABGR32: u32 = 4;
pub const PIXFMT_XBGR32: u32 = 5;
pub const PIXFMT_ARGB32: u32 = 6;
pub const PIXFMT_XRGB32: u32 = 7;

pub const CODEC_FLAG_10BIT_P010: u32 = 1 << 0;
pub const CODEC_FLAG_LOW_LATENCY: u32 = 1 << 1;

pub const ENC_CAP_FLAG_CBR: u32 = 1 << 0;
pub const ENC_CAP_FLAG_VBR: u32 = 1 << 1;
pub const ENC_CAP_FLAG_LOW_LATENCY: u32 = 1 << 2;

pub const ENC_INPUT_KIND_MEMFD: u32 = 0;
pub const ENC_INPUT_KIND_LOCAL_FRAME: u32 = 1;
pub const ENC_INPUT_KIND_AHB_POOL: u32 = 2;

pub const ENC_BITRATE_MODE_VBR: u32 = 0;
pub const ENC_BITRATE_MODE_CBR: u32 = 1;

pub const ENC_INPUT_FLAG_FORCE_KEYFRAME: u32 = 1 << 0;
pub const ENC_INPUT_FLAG_HAS_FENCE: u32 = 1 << 1;

pub const ENC_OUTPUT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const ENC_OUTPUT_FLAG_CODEC_CONFIG: u32 = 1 << 1;
pub const ENC_OUTPUT_FLAG_EOS: u32 = 1 << 2;

pub const ENC_PARAM_BITRATE: u32 = 1 << 0;
pub const ENC_PARAM_FORCE_KEYFRAME: u32 = 1 << 1;
pub const ENC_PARAM_FPS: u32 = 1 << 2;

pub const VIDEO_CREATE_FLAG_CPU_READABLE: u32 = 1 << 0;
pub const VIDEO_CREATE_FLAG_10BIT: u32 = 1 << 1;

pub const VIDEO_INPUT_FLAG_KEYFRAME: u32 = 1 << 0;
pub const VIDEO_INPUT_FLAG_CONFIG: u32 = 1 << 1;
pub const VIDEO_INPUT_FLAG_EOS: u32 = 1 << 2;

// Android MediaFormat.KEY_COLOR_* integer constants.
pub const COLOR_STANDARD_BT709: u32 = 1;
pub const COLOR_STANDARD_BT601_PAL: u32 = 2;
pub const COLOR_STANDARD_BT601_NTSC: u32 = 4;
pub const COLOR_STANDARD_BT2020: u32 = 6;

pub const COLOR_TRANSFER_LINEAR: u32 = 1;
pub const COLOR_TRANSFER_SDR_VIDEO: u32 = 3;
pub const COLOR_TRANSFER_ST2084: u32 = 6;
pub const COLOR_TRANSFER_HLG: u32 = 7;

pub const COLOR_RANGE_FULL: u32 = 1;
pub const COLOR_RANGE_LIMITED: u32 = 2;

/// `(codec_id, max_width, max_height, flags)`
pub type DecoderCapWire = (u32, u32, u32, u32);

/// `(codec_id, max_width, max_height, min_width, min_height, width_alignment, height_alignment, max_bitrate, max_fps, flags)`
pub type EncoderCapWire = (u32, u32, u32, u32, u32, u32, u32, u32, u32, u32);

/// `(width, height, stride_y, stride_uv, uv_offset)`
pub type EncGeometryWire = (u32, u32, u32, u32, u32);

/// `(bitrate, bitrate_mode, fps_num, fps_den, gop_size, profile, level, prepend_sps_pps)`
pub type EncRateCtrlWire = (u32, u32, u32, u32, u32, u32, u32, u32);

/// `(color_standard, color_transfer, color_range)`
pub type ColorWire = (u32, u32, u32);

/// `(left, top, width, height)`
pub type CropWire = (u32, u32, u32, u32);

/// `(pool_id, buf_id, generation)`
pub type AhbRefWire = (u64, u64, u64);

#[async_trait::async_trait]
pub trait CodecService: Send + Sync + 'static {
    // Decoder methods
    async fn query_caps(&self) -> asl_dbus::Result<Vec<DecoderCapWire>>;
    async fn create(
        &self,
        codec_id: u32,
        width: u32,
        height: u32,
        pool_size: u32,
        flags: u32,
    ) -> asl_dbus::Result<()>;
    async fn queue_input(
        &self,
        buf_index: u32,
        offset: u32,
        length: u32,
        flags: u32,
        pts_us: i64,
        memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()>;
    async fn queue_capture(
        &self,
        cap_index: u32,
        cpu_memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()>;
    async fn release_capture(&self, cap_index: u32) -> asl_dbus::Result<()>;
    async fn flush(&self) -> asl_dbus::Result<()>;
    async fn drain(&self) -> asl_dbus::Result<()>;
    async fn read_frame(&self, frame_handle: u32, dst_fd: ZbusOwnedFd) -> asl_dbus::Result<()>;
    async fn destroy(&self) -> asl_dbus::Result<()>;

    // Cross-process AHB pool brokering
    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64>;
    async fn attach_ahb_producer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64>;
    async fn lease_frame(
        &self,
        frame_handle: u32,
        peer_id: u64,
    ) -> asl_dbus::Result<(u64, u64, u64)>;

    // Encoder methods
    async fn enc_query_caps(&self) -> asl_dbus::Result<Vec<EncoderCapWire>>;
    async fn enc_create(
        &self,
        codec_id: u32,
        pixfmt: u32,
        geometry: EncGeometryWire,
        rate_ctrl: EncRateCtrlWire,
        color: ColorWire,
    ) -> asl_dbus::Result<()>;
    async fn enc_register_output_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()>;
    async fn enc_register_capture_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()>;
    async fn enc_queue_input(
        &self,
        buf_index: u32,
        input_kind: u32,
        length: u32,
        stride_y: u32,
        stride_uv: u32,
        uv_offset: u32,
        pixfmt: u32,
        flags: u32,
        pts_us: i64,
        local_frame_handle: u32,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        fds: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()>;
    async fn enc_queue_capture(&self, cap_index: u32) -> asl_dbus::Result<()>;
    async fn enc_set_params(
        &self,
        mask: u32,
        bitrate: u32,
        force_keyframe: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> asl_dbus::Result<()>;
    async fn enc_drain(&self) -> asl_dbus::Result<()>;
    async fn enc_flush(&self) -> asl_dbus::Result<()>;
    async fn enc_destroy(&self) -> asl_dbus::Result<()>;
}

/// Thin `zbus` interface adapter delegating to [`CodecService`].
/// Also generates [`CodecProxy`] and exports introspection XML for `dbus-codegen-go`.
pub struct CodecInterface(Option<Arc<dyn CodecService>>);

impl CodecInterface {
    pub fn new(service: Arc<dyn CodecService>) -> Self {
        Self(Some(service))
    }

    pub(crate) fn introspect_stub() -> Self {
        Self(None)
    }

    fn svc(&self) -> &dyn CodecService {
        self.0
            .as_deref()
            .expect("CodecInterface introspect stub invoked at runtime")
    }
}

#[zbus::interface(
    name = "dev.asl.Codec1",
    proxy(
        default_service = "dev.asl.Codec1",
        default_path = "/dev/asl/Codec",
        async_name = "CodecProxy",
    )
)]
impl CodecInterface {
    #[zbus(out_args("caps"))]
    async fn query_caps(&self) -> asl_dbus::Result<Vec<DecoderCapWire>> {
        self.svc().query_caps().await
    }

    async fn create(
        &self,
        codec_id: u32,
        width: u32,
        height: u32,
        pool_size: u32,
        flags: u32,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .create(codec_id, width, height, pool_size, flags)
            .await
    }

    async fn queue_input(
        &self,
        buf_index: u32,
        offset: u32,
        length: u32,
        flags: u32,
        pts_us: i64,
        memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .queue_input(buf_index, offset, length, flags, pts_us, memfd)
            .await
    }

    async fn queue_capture(
        &self,
        cap_index: u32,
        cpu_memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        self.svc().queue_capture(cap_index, cpu_memfd).await
    }

    async fn release_capture(&self, cap_index: u32) -> asl_dbus::Result<()> {
        self.svc().release_capture(cap_index).await
    }

    async fn flush(&self) -> asl_dbus::Result<()> {
        self.svc().flush().await
    }

    async fn drain(&self) -> asl_dbus::Result<()> {
        self.svc().drain().await
    }

    async fn read_frame(&self, frame_handle: u32, dst_fd: ZbusOwnedFd) -> asl_dbus::Result<()> {
        self.svc().read_frame(frame_handle, dst_fd).await
    }

    async fn destroy(&self) -> asl_dbus::Result<()> {
        self.svc().destroy().await
    }

    #[zbus(out_args("peer_id"))]
    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.svc().attach_ahb_consumer(ctrl_fd, side_fd).await
    }

    #[zbus(out_args("peer_id"))]
    async fn attach_ahb_producer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.svc().attach_ahb_producer(ctrl_fd, side_fd).await
    }

    #[zbus(out_args("pool_id", "buf_id", "generation"))]
    async fn lease_frame(
        &self,
        frame_handle: u32,
        peer_id: u64,
    ) -> asl_dbus::Result<(u64, u64, u64)> {
        self.svc().lease_frame(frame_handle, peer_id).await
    }

    #[zbus(out_args("caps"))]
    async fn enc_query_caps(&self) -> asl_dbus::Result<Vec<EncoderCapWire>> {
        self.svc().enc_query_caps().await
    }

    async fn enc_create(
        &self,
        codec_id: u32,
        pixfmt: u32,
        geometry: EncGeometryWire,
        rate_ctrl: EncRateCtrlWire,
        color: ColorWire,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .enc_create(codec_id, pixfmt, geometry, rate_ctrl, color)
            .await
    }

    async fn enc_register_output_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .enc_register_output_slot(slot_index, size, memfd)
            .await
    }

    async fn enc_register_capture_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .enc_register_capture_slot(slot_index, size, memfd)
            .await
    }

    async fn enc_queue_input(
        &self,
        buf_index: u32,
        input_kind: u32,
        length: u32,
        stride_y: u32,
        stride_uv: u32,
        uv_offset: u32,
        pixfmt: u32,
        flags: u32,
        pts_us: i64,
        local_frame_handle: u32,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        fds: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .enc_queue_input(
                buf_index,
                input_kind,
                length,
                stride_y,
                stride_uv,
                uv_offset,
                pixfmt,
                flags,
                pts_us,
                local_frame_handle,
                peer_channel_id,
                pool_id,
                buf_id,
                generation,
                fds,
            )
            .await
    }

    async fn enc_queue_capture(&self, cap_index: u32) -> asl_dbus::Result<()> {
        self.svc().enc_queue_capture(cap_index).await
    }

    async fn enc_set_params(
        &self,
        mask: u32,
        bitrate: u32,
        force_keyframe: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> asl_dbus::Result<()> {
        self.svc()
            .enc_set_params(mask, bitrate, force_keyframe, fps_num, fps_den)
            .await
    }

    async fn enc_drain(&self) -> asl_dbus::Result<()> {
        self.svc().enc_drain().await
    }

    async fn enc_flush(&self) -> asl_dbus::Result<()> {
        self.svc().enc_flush().await
    }

    async fn enc_destroy(&self) -> asl_dbus::Result<()> {
        self.svc().enc_destroy().await
    }

    #[zbus(signal)]
    pub async fn input_done(
        emitter: &SignalEmitter<'_>,
        buf_index: u32,
        status: i32,
    ) -> zbus::Result<()>;

    /// `dims = (width, height, stride_y, stride_uv, uv_offset)`,
    /// `crop = (left, top, width, height)`,
    /// `color = (standard, transfer, range)`,
    /// `ahb = (pool_id, buf_id, generation)`.
    #[zbus(signal)]
    pub async fn output_ready(
        emitter: &SignalEmitter<'_>,
        cap_index: u32,
        frame_handle: u32,
        fourcc: u32,
        pts_us: i64,
        flags: u32,
        dims: EncGeometryWire,
        crop: CropWire,
        color: ColorWire,
        ahb: AhbRefWire,
        fence: Vec<ZbusOwnedFd>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn source_change(
        emitter: &SignalEmitter<'_>,
        width: u32,
        height: u32,
        crop_left: u32,
        crop_top: u32,
        crop_width: u32,
        crop_height: u32,
        fourcc: u32,
        color_standard: u32,
        color_transfer: u32,
        color_range: u32,
        min_capture_bufs: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn eos(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn error(emitter: &SignalEmitter<'_>, error_name: String) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn enc_input_done(
        emitter: &SignalEmitter<'_>,
        buf_index: u32,
        status: i32,
        release_fence: Vec<ZbusOwnedFd>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn enc_output_ready(
        emitter: &SignalEmitter<'_>,
        cap_index: u32,
        bytes_used: u32,
        flags: u32,
        pts_us: i64,
    ) -> zbus::Result<()>;
}
