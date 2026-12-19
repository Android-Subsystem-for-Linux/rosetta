//! 从 `contracts/abi/{shim,kms,video,input}` 的单源 Rust 定义生成 Go 协议常量与布局偏移，
//! 供 `runtime/core/sentry` 的设备驱动在编译期直接消费，消除跨语言手写重复与偏移漂移。

use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    io::Write,
    mem::{offset_of, size_of},
    path::Path,
    process::{Command, Stdio},
};

const USAGE: &str = "usage: abi-codegen shim-go|kms-go|video-go|input-go|tpm-go OUTPUT.go";

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["shim-go", out] => emit_shim_go(Path::new(out)),
        ["kms-go", out] => emit_kms_go(Path::new(out)),
        ["video-go", out] => emit_video_go(Path::new(out)),
        ["input-go", out] => emit_input_go(Path::new(out)),
        ["tpm-go", out] => emit_tpm_go(Path::new(out)),
        _ => bail!(USAGE),
    }
}

fn emit_shim_go(output: &Path) -> Result<()> {
    use asl_abi_shim::*;
    let constants = [
        ("PrepareExecution", SHIM_PREPARE_EXECUTION as u64),
        ("ConfigSize", size_of::<ExecutionConfig>() as u64),
        ("ConfigISA", offset_of!(ExecutionConfig, isa) as u64),
        (
            "ConfigNaNMode",
            offset_of!(ExecutionConfig, nan_mode) as u64,
        ),
        (
            "ConfigRoundMode",
            offset_of!(ExecutionConfig, round_mode) as u64,
        ),
        (
            "ConfigBridgeCache",
            offset_of!(ExecutionConfig, bridge_cache) as u64,
        ),
        (
            "ConfigSyscallMap",
            offset_of!(ExecutionConfig, syscall_map) as u64,
        ),
        ("SyscallSlots", EXECUTION_SYSCALL_SLOTS as u64),
        ("SyscallMax", EXECUTION_SYSCALL_MAX as u64),
        ("BridgeCacheSize", size_of::<ExecutionBridgeCache>() as u64),
        ("ISAX64", EXECUTION_ISA_X64 as u64),
        ("NaNModes", EXECUTION_NAN_MODES as u64),
        ("RoundModes", EXECUTION_ROUND_MODES as u64),
        ("ImageSize", EXECUTION_IMAGE_SIZE as u64),
        ("ImageConfig", EXECUTION_CONFIG as u64),
    ];
    emit_go_constants("contracts/abi/shim/src/lib.rs", "shim", &constants, output)
}

fn emit_kms_go(output: &Path) -> Result<()> {
    use asl_abi_kms::*;
    let constants = [
        ("kmsWireHeaderSize", KMS_WIRE_HEADER_SIZE as u64),
        ("kmsWireDisplayInfoHdr", KMS_WIRE_DISPLAY_INFO_HDR as u64),
        ("kmsWireAddFBSize", KMS_WIRE_ADD_FB_SIZE as u64),
        ("kmsWireCommitHdr", KMS_WIRE_COMMIT_HDR as u64),
        ("kmsWirePlaneSize", KMS_WIRE_PLANE_SIZE as u64),
        ("kmsWireRectSize", KMS_WIRE_RECT_SIZE as u64),
        ("kmsWireDirtyFBHdr", KMS_WIRE_DIRTY_FB_HDR as u64),
        ("kmsWireFlipEventSize", KMS_WIRE_FLIP_EVENT_SIZE as u64),
        ("kmsWireVBlankEventSize", KMS_WIRE_VBLANK_EVENT_SIZE as u64),
        ("kmsWireMaxRecv", KMS_WIRE_MAX_RECV as u64),
        ("kmsWireMaxRects", KMS_WIRE_MAX_RECTS as u64),
        ("kmsWireMaxFormats", KMS_WIRE_MAX_FORMATS as u64),
        ("kmsNumPlanes", KMS_NUM_PLANES as u64),
        ("kmsOpGetDisplayInfo", KMS_OP_GET_DISPLAY_INFO as u64),
        ("kmsOpAddFB", KMS_OP_ADD_FB as u64),
        ("kmsOpRmFB", KMS_OP_RM_FB as u64),
        ("kmsOpAtomicCommit", KMS_OP_ATOMIC_COMMIT as u64),
        ("kmsOpWaitVBlank", KMS_OP_WAIT_VBLANK as u64),
        ("kmsOpDirtyFB", KMS_OP_DIRTY_FB as u64),
        ("kmsEventDisplayChanged", KMS_EVENT_DISPLAY_CHANGED as u64),
        ("kmsEventFlipComplete", KMS_EVENT_FLIP_COMPLETE as u64),
        ("kmsEventVBlank", KMS_EVENT_VBLANK as u64),
        ("kmsBufKindDumb", KMS_BUF_KIND_DUMB as u64),
        ("kmsBufKindVirtgpuRes", KMS_BUF_KIND_VIRTGPU_RES as u64),
        ("kmsBufKindVideoFrame", KMS_BUF_KIND_VIDEO_FRAME as u64),
        ("kmsCommitFlagTestOnly", KMS_COMMIT_FLAG_TEST_ONLY as u64),
        (
            "kmsCommitFlagAllowModeset",
            KMS_COMMIT_FLAG_ALLOW_MODESET as u64,
        ),
        (
            "kmsCommitFlagWantFlipEvent",
            KMS_COMMIT_FLAG_WANT_FLIP_EVENT as u64,
        ),
        ("kmsDisplayFlagAttached", KMS_DISPLAY_FLAG_ATTACHED as u64),
        (
            "kmsDisplayFlagOutputMgrActive",
            KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE as u64,
        ),
        ("kmsBlendNone", KMS_BLEND_NONE as u64),
        ("kmsBlendPremultiplied", KMS_BLEND_PREMULTIPLIED as u64),
        ("kmsBlendCoverage", KMS_BLEND_COVERAGE as u64),
        // Wire field offsets.
        ("kmsHdrOffOp", offset_of!(KmsWireHeader, op) as u64),
        ("kmsHdrOffReqID", offset_of!(KmsWireHeader, req_id) as u64),
        ("kmsHdrOffFlags", offset_of!(KmsWireHeader, flags) as u64),
        (
            "kmsHdrOffPayloadLen",
            offset_of!(KmsWireHeader, payload_len) as u64,
        ),
        (
            "kmsDisplayOffWidth",
            offset_of!(KmsDisplayInfoHeader, width) as u64,
        ),
        (
            "kmsDisplayOffHeight",
            offset_of!(KmsDisplayInfoHeader, height) as u64,
        ),
        (
            "kmsDisplayOffRefreshMHz",
            offset_of!(KmsDisplayInfoHeader, refresh_mhz) as u64,
        ),
        (
            "kmsDisplayOffMMWidth",
            offset_of!(KmsDisplayInfoHeader, mm_width) as u64,
        ),
        (
            "kmsDisplayOffMMHeight",
            offset_of!(KmsDisplayInfoHeader, mm_height) as u64,
        ),
        (
            "kmsDisplayOffGeneration",
            offset_of!(KmsDisplayInfoHeader, generation) as u64,
        ),
        (
            "kmsDisplayOffFlags",
            offset_of!(KmsDisplayInfoHeader, flags) as u64,
        ),
        (
            "kmsDisplayOffNumFormats",
            offset_of!(KmsDisplayInfoHeader, num_formats) as u64,
        ),
        ("kmsAddFBOffFBID", offset_of!(KmsAddFb, fb_id) as u64),
        ("kmsAddFBOffBufKind", offset_of!(KmsAddFb, buf_kind) as u64),
        (
            "kmsAddFBOffResHandle",
            offset_of!(KmsAddFb, res_handle) as u64,
        ),
        ("kmsAddFBOffWidth", offset_of!(KmsAddFb, width) as u64),
        ("kmsAddFBOffHeight", offset_of!(KmsAddFb, height) as u64),
        ("kmsAddFBOffFourcc", offset_of!(KmsAddFb, fourcc) as u64),
        ("kmsAddFBOffPitch", offset_of!(KmsAddFb, pitch) as u64),
        ("kmsAddFBOffOffset", offset_of!(KmsAddFb, offset) as u64),
        ("kmsAddFBOffModifier", offset_of!(KmsAddFb, modifier) as u64),
        (
            "kmsCommitOffCommitID",
            offset_of!(KmsCommitHeader, commit_id) as u64,
        ),
        (
            "kmsCommitOffActive",
            offset_of!(KmsCommitHeader, active) as u64,
        ),
        (
            "kmsCommitOffFlags",
            offset_of!(KmsCommitHeader, flags) as u64,
        ),
        (
            "kmsCommitOffNumPlanes",
            offset_of!(KmsCommitHeader, num_planes) as u64,
        ),
        (
            "kmsCommitOffTotalRects",
            offset_of!(KmsCommitHeader, total_rects) as u64,
        ),
        ("kmsPlaneOffIdx", offset_of!(KmsPlane, plane_idx) as u64),
        ("kmsPlaneOffFBID", offset_of!(KmsPlane, fb_id) as u64),
        ("kmsPlaneOffSrcX", offset_of!(KmsPlane, src_x) as u64),
        ("kmsPlaneOffSrcY", offset_of!(KmsPlane, src_y) as u64),
        ("kmsPlaneOffSrcW", offset_of!(KmsPlane, src_w) as u64),
        ("kmsPlaneOffSrcH", offset_of!(KmsPlane, src_h) as u64),
        ("kmsPlaneOffCrtcX", offset_of!(KmsPlane, crtc_x) as u64),
        ("kmsPlaneOffCrtcY", offset_of!(KmsPlane, crtc_y) as u64),
        ("kmsPlaneOffCrtcW", offset_of!(KmsPlane, crtc_w) as u64),
        ("kmsPlaneOffCrtcH", offset_of!(KmsPlane, crtc_h) as u64),
        (
            "kmsPlaneOffHotspotX",
            offset_of!(KmsPlane, hotspot_x) as u64,
        ),
        (
            "kmsPlaneOffHotspotY",
            offset_of!(KmsPlane, hotspot_y) as u64,
        ),
        ("kmsPlaneOffAlpha", offset_of!(KmsPlane, alpha) as u64),
        (
            "kmsPlaneOffBlendMode",
            offset_of!(KmsPlane, blend_mode) as u64,
        ),
        (
            "kmsPlaneOffFenceIdx",
            offset_of!(KmsPlane, fence_idx) as u64,
        ),
        (
            "kmsPlaneOffDamageCount",
            offset_of!(KmsPlane, damage_count) as u64,
        ),
        ("kmsRectOffX1", offset_of!(KmsRect, x1) as u64),
        ("kmsRectOffY1", offset_of!(KmsRect, y1) as u64),
        ("kmsRectOffX2", offset_of!(KmsRect, x2) as u64),
        ("kmsRectOffY2", offset_of!(KmsRect, y2) as u64),
        (
            "kmsFlipOffCommitID",
            offset_of!(KmsFlipCompleteEvent, commit_id) as u64,
        ),
        (
            "kmsFlipOffSeq",
            offset_of!(KmsFlipCompleteEvent, seq) as u64,
        ),
        (
            "kmsFlipOffTsNs",
            offset_of!(KmsFlipCompleteEvent, ts_ns) as u64,
        ),
        ("kmsVBlankOffSeq", offset_of!(KmsVBlankEvent, seq) as u64),
        ("kmsVBlankOffTsNs", offset_of!(KmsVBlankEvent, ts_ns) as u64),
    ];
    emit_go_constants(
        "contracts/abi/kms/src/lib.rs",
        "virtgpu",
        &constants,
        output,
    )
}

fn emit_video_go(output: &Path) -> Result<()> {
    use asl_abi_video::*;
    let constants = [
        ("codecH264", CODEC_H264 as u64),
        ("codecHEVC", CODEC_HEVC as u64),
        ("codecVP8", CODEC_VP8 as u64),
        ("codecVP9", CODEC_VP9 as u64),
        ("codecAV1", CODEC_AV1 as u64),
        ("codecFlag10BitP010", CODEC_FLAG_10BIT_P010 as u64),
        ("codecFlagLowLatency", CODEC_FLAG_LOW_LATENCY as u64),
        (
            "videoCreateFlagCPUReadable",
            VIDEO_CREATE_FLAG_CPU_READABLE as u64,
        ),
        ("videoCreateFlag10Bit", VIDEO_CREATE_FLAG_10BIT as u64),
        ("videoInputFlagKeyframe", VIDEO_INPUT_FLAG_KEYFRAME as u64),
        ("videoInputFlagConfig", VIDEO_INPUT_FLAG_CONFIG as u64),
        ("videoInputFlagEOS", VIDEO_INPUT_FLAG_EOS as u64),
        ("videoCmdQueryCaps", VIDEO_CMD_QUERY_CAPS as u64),
        ("videoCmdCreate", VIDEO_CMD_CREATE as u64),
        ("videoCmdQueueInput", VIDEO_CMD_QUEUE_INPUT as u64),
        ("videoCmdQueueCapture", VIDEO_CMD_QUEUE_CAPTURE as u64),
        ("videoCmdReleaseCapture", VIDEO_CMD_RELEASE_CAPTURE as u64),
        ("videoCmdFlush", VIDEO_CMD_FLUSH as u64),
        ("videoCmdDrain", VIDEO_CMD_DRAIN as u64),
        ("videoCmdReadFrame", VIDEO_CMD_READ_FRAME as u64),
        ("videoCmdDestroy", VIDEO_CMD_DESTROY as u64),
        ("videoRespOK", VIDEO_RESP_OK as u64),
        ("videoRespCaps", VIDEO_RESP_CAPS as u64),
        ("videoEvtInputDone", VIDEO_EVT_INPUT_DONE as u64),
        ("videoEvtOutputReady", VIDEO_EVT_OUTPUT_READY as u64),
        ("videoEvtSourceChange", VIDEO_EVT_SOURCE_CHANGE as u64),
        ("videoEvtEOS", VIDEO_EVT_EOS as u64),
        ("videoEvtError", VIDEO_EVT_ERROR as u64),
        ("colorStdBT709", COLOR_STANDARD_BT709 as u64),
        ("colorStdBT601PAL", COLOR_STANDARD_BT601_PAL as u64),
        ("colorStdBT601NTSC", COLOR_STANDARD_BT601_NTSC as u64),
        ("colorStdBT2020", COLOR_STANDARD_BT2020 as u64),
        ("colorXferLinear", COLOR_TRANSFER_LINEAR as u64),
        ("colorXferSDRVideo", COLOR_TRANSFER_SDR_VIDEO as u64),
        ("colorXferST2084", COLOR_TRANSFER_ST2084 as u64),
        ("colorXferHLG", COLOR_TRANSFER_HLG as u64),
        ("colorRangeFull", COLOR_RANGE_FULL as u64),
        ("colorRangeLimited", COLOR_RANGE_LIMITED as u64),
        // Wire struct sizes & offsets.
        ("videoMsgHdrSize", size_of::<VideoMsgHeader>() as u64),
        ("videoRespOKSize", size_of::<VideoRespOk>() as u64),
        (
            "videoRespCapsHdrSize",
            size_of::<VideoRespCapsHeader>() as u64,
        ),
        ("videoCodecCapSize", size_of::<VideoCodecCapWire>() as u64),
        ("videoCreateReqSize", size_of::<VideoCreateReq>() as u64),
        (
            "videoQueueInputReqSize",
            size_of::<VideoQueueInputReq>() as u64,
        ),
        ("videoSlotReqSize", size_of::<VideoSlotReq>() as u64),
        (
            "videoEvtInputDoneSize",
            size_of::<VideoEvtInputDone>() as u64,
        ),
        (
            "videoEvtOutputReadySize",
            size_of::<VideoEvtOutputReady>() as u64,
        ),
        (
            "videoEvtSourceChangeSize",
            size_of::<VideoEvtSourceChange>() as u64,
        ),
        ("videoEvtErrorSize", size_of::<VideoEvtError>() as u64),
        ("videoOffOpcode", offset_of!(VideoMsgHeader, opcode) as u64),
        ("videoOffSeq", offset_of!(VideoMsgHeader, seq) as u64),
        (
            "videoRespOKOffStatus",
            offset_of!(VideoRespOk, status) as u64,
        ),
        (
            "videoRespCapsOffCount",
            offset_of!(VideoRespCapsHeader, count) as u64,
        ),
        (
            "videoCapOffCodecID",
            offset_of!(VideoCodecCapWire, codec_id) as u64,
        ),
        (
            "videoCapOffMaxWidth",
            offset_of!(VideoCodecCapWire, max_width) as u64,
        ),
        (
            "videoCapOffMaxHeight",
            offset_of!(VideoCodecCapWire, max_height) as u64,
        ),
        (
            "videoCapOffFlags",
            offset_of!(VideoCodecCapWire, flags) as u64,
        ),
        (
            "videoCreateOffCodecID",
            offset_of!(VideoCreateReq, codec_id) as u64,
        ),
        (
            "videoCreateOffWidth",
            offset_of!(VideoCreateReq, width) as u64,
        ),
        (
            "videoCreateOffHeight",
            offset_of!(VideoCreateReq, height) as u64,
        ),
        (
            "videoCreateOffPoolSize",
            offset_of!(VideoCreateReq, pool_size) as u64,
        ),
        (
            "videoCreateOffFlags",
            offset_of!(VideoCreateReq, flags) as u64,
        ),
        (
            "videoQueueInOffBufIndex",
            offset_of!(VideoQueueInputReq, buf_index) as u64,
        ),
        (
            "videoQueueInOffOffset",
            offset_of!(VideoQueueInputReq, offset) as u64,
        ),
        (
            "videoQueueInOffLength",
            offset_of!(VideoQueueInputReq, length) as u64,
        ),
        (
            "videoQueueInOffFlags",
            offset_of!(VideoQueueInputReq, flags) as u64,
        ),
        (
            "videoQueueInOffPtsUs",
            offset_of!(VideoQueueInputReq, pts_us) as u64,
        ),
        (
            "videoSlotOffIndex",
            offset_of!(VideoSlotReq, index_or_handle) as u64,
        ),
        (
            "videoEvtInDoneOffBufIndex",
            offset_of!(VideoEvtInputDone, buf_index) as u64,
        ),
        (
            "videoEvtInDoneOffStatus",
            offset_of!(VideoEvtInputDone, status) as u64,
        ),
        (
            "videoEvtOutOffCapIndex",
            offset_of!(VideoEvtOutputReady, cap_index) as u64,
        ),
        (
            "videoEvtOutOffFrameHandle",
            offset_of!(VideoEvtOutputReady, frame_handle) as u64,
        ),
        (
            "videoEvtOutOffWidth",
            offset_of!(VideoEvtOutputReady, width) as u64,
        ),
        (
            "videoEvtOutOffHeight",
            offset_of!(VideoEvtOutputReady, height) as u64,
        ),
        (
            "videoEvtOutOffStrideY",
            offset_of!(VideoEvtOutputReady, stride_y) as u64,
        ),
        (
            "videoEvtOutOffStrideUV",
            offset_of!(VideoEvtOutputReady, stride_uv) as u64,
        ),
        (
            "videoEvtOutOffUVOffset",
            offset_of!(VideoEvtOutputReady, uv_offset) as u64,
        ),
        (
            "videoEvtOutOffFourcc",
            offset_of!(VideoEvtOutputReady, fourcc) as u64,
        ),
        (
            "videoEvtOutOffPtsUs",
            offset_of!(VideoEvtOutputReady, pts_us) as u64,
        ),
        (
            "videoEvtOutOffFlags",
            offset_of!(VideoEvtOutputReady, flags) as u64,
        ),
        (
            "videoEvtOutOffCropLeft",
            offset_of!(VideoEvtOutputReady, crop_left) as u64,
        ),
        (
            "videoEvtOutOffCropTop",
            offset_of!(VideoEvtOutputReady, crop_top) as u64,
        ),
        (
            "videoEvtOutOffCropWidth",
            offset_of!(VideoEvtOutputReady, crop_width) as u64,
        ),
        (
            "videoEvtOutOffCropHeight",
            offset_of!(VideoEvtOutputReady, crop_height) as u64,
        ),
        (
            "videoEvtOutOffColorStd",
            offset_of!(VideoEvtOutputReady, color_standard) as u64,
        ),
        (
            "videoEvtOutOffColorXfer",
            offset_of!(VideoEvtOutputReady, color_transfer) as u64,
        ),
        (
            "videoEvtOutOffColorRange",
            offset_of!(VideoEvtOutputReady, color_range) as u64,
        ),
        (
            "videoEvtOutOffHasFence",
            offset_of!(VideoEvtOutputReady, has_fence) as u64,
        ),
        (
            "videoEvtSrcOffWidth",
            offset_of!(VideoEvtSourceChange, width) as u64,
        ),
        (
            "videoEvtSrcOffHeight",
            offset_of!(VideoEvtSourceChange, height) as u64,
        ),
        (
            "videoEvtSrcOffCropLeft",
            offset_of!(VideoEvtSourceChange, crop_left) as u64,
        ),
        (
            "videoEvtSrcOffCropTop",
            offset_of!(VideoEvtSourceChange, crop_top) as u64,
        ),
        (
            "videoEvtSrcOffCropWidth",
            offset_of!(VideoEvtSourceChange, crop_width) as u64,
        ),
        (
            "videoEvtSrcOffCropHeight",
            offset_of!(VideoEvtSourceChange, crop_height) as u64,
        ),
        (
            "videoEvtSrcOffFourcc",
            offset_of!(VideoEvtSourceChange, fourcc) as u64,
        ),
        (
            "videoEvtSrcOffColorStd",
            offset_of!(VideoEvtSourceChange, color_standard) as u64,
        ),
        (
            "videoEvtSrcOffColorXfer",
            offset_of!(VideoEvtSourceChange, color_transfer) as u64,
        ),
        (
            "videoEvtSrcOffColorRange",
            offset_of!(VideoEvtSourceChange, color_range) as u64,
        ),
        (
            "videoEvtSrcOffMinCaptureBufs",
            offset_of!(VideoEvtSourceChange, min_capture_bufs) as u64,
        ),
        (
            "videoEvtErrOffErrno",
            offset_of!(VideoEvtError, errno) as u64,
        ),
    ];
    emit_go_constants("contracts/abi/video/src/lib.rs", "v4l2", &constants, output)
}

fn emit_input_go(output: &Path) -> Result<()> {
    use asl_abi_input::*;
    let constants = [
        ("NumDevices", NUM_DEVICES as u64),
        ("DevTouch", DEV_TOUCH as u64),
        ("DevKeyboard", DEV_KEYBOARD as u64),
        ("DevRelMouse", DEV_REL_MOUSE as u64),
        ("DevAbsMouse", DEV_ABS_MOUSE as u64),
        ("PacketDevGeometry", DEV_GEOMETRY as u64),
        ("inputPacketHeaderBytes", PACKET_HEADER_BYTES as u64),
        ("inputEventWireBytes", EVENT_SIZE_BYTES as u64),
        ("inputGeometryPacketBytes", GEOMETRY_PACKET_BYTES as u64),
        ("inputMaxEventsPerPacket", MAX_EVENTS_PER_PACKET as u64),
        ("absCoordMax", ABS_MAX as u64),
        ("mtMaxSlots", MAX_TOUCH_SLOTS as u64),
        (
            "inputGeomOffWidthMM",
            offset_of!(GeometryPacket, width_mm) as u64,
        ),
        (
            "inputGeomOffHeightMM",
            offset_of!(GeometryPacket, height_mm) as u64,
        ),
        ("inputEvtOffSec", offset_of!(InputEventWire, sec) as u64),
        ("inputEvtOffUsec", offset_of!(InputEventWire, usec) as u64),
        (
            "inputEvtOffType",
            offset_of!(InputEventWire, ev_type) as u64,
        ),
        ("inputEvtOffCode", offset_of!(InputEventWire, code) as u64),
        ("inputEvtOffValue", offset_of!(InputEventWire, value) as u64),
    ];
    emit_go_constants(
        "contracts/abi/input/src/lib.rs",
        "vinput",
        &constants,
        output,
    )
}

fn emit_tpm_go(output: &Path) -> Result<()> {
    use asl_abi_tpm::*;
    let constants = [
        ("tpmCmdTransmit", TPM_CMD_TRANSMIT as u64),
        ("tpmCmdCancel", TPM_CMD_CANCEL as u64),
        ("tpmCmdSnapshot", TPM_CMD_SNAPSHOT as u64),
        ("tpmCmdRestore", TPM_CMD_RESTORE as u64),
        ("tpmRespOK", TPM_RESP_OK as u64),
        ("tpmRespErr", TPM_RESP_ERR as u64),
        ("tpmFrameHeaderSize", TPM_FRAME_HEADER_SIZE as u64),
        ("tpmMaxPayloadSize", TPM_MAX_PAYLOAD_SIZE as u64),
        ("tpmMaxWireSize", TPM_MAX_WIRE_SIZE as u64),
        ("tpmReqHdrSize", size_of::<TpmReqHeader>() as u64),
        ("tpmRespHdrSize", size_of::<TpmRespHeader>() as u64),
        ("tpmReqOffOpcode", offset_of!(TpmReqHeader, opcode) as u64),
        ("tpmReqOffSeq", offset_of!(TpmReqHeader, seq) as u64),
        (
            "tpmReqOffPayloadLen",
            offset_of!(TpmReqHeader, payload_len) as u64,
        ),
        ("tpmReqOffFlags", offset_of!(TpmReqHeader, flags) as u64),
        ("tpmRespOffOpcode", offset_of!(TpmRespHeader, opcode) as u64),
        ("tpmRespOffSeq", offset_of!(TpmRespHeader, seq) as u64),
        ("tpmRespOffStatus", offset_of!(TpmRespHeader, status) as u64),
        (
            "tpmRespOffPayloadLen",
            offset_of!(TpmRespHeader, payload_len) as u64,
        ),
    ];
    emit_go_constants("contracts/abi/tpm/src/lib.rs", "vtpm", &constants, output)
}

fn emit_go_constants(
    source: &str,
    package: &str,
    constants: &[(&str, u64)],
    output: &Path,
) -> Result<()> {
    let mut text = format!(
        "// Code generated from {source} by tools/abi-codegen; DO NOT EDIT.\n\n\
         package {package}\n\nconst (\n"
    );
    for &(name, value) in constants {
        text.push_str(&format!("\t{name} = {value}\n"));
    }
    text.push_str(")\n");

    let formatted = match env::var_os("GOFMT") {
        Some(gofmt) => run_gofmt(&gofmt, text.as_bytes())?,
        None => text.into_bytes(),
    };

    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    }
    fs::write(output, &formatted).with_context(|| format!("write {}", output.display()))
}

fn run_gofmt(gofmt: &std::ffi::OsStr, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new(gofmt)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn gofmt")?;
    child
        .stdin
        .take()
        .context("gofmt stdin")?
        .write_all(input)
        .context("write gofmt stdin")?;
    let out = child.wait_with_output().context("wait gofmt")?;
    if !out.status.success() {
        bail!(
            "gofmt failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(out.stdout)
}
