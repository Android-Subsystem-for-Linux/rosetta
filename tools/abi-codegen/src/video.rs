use std::mem::{offset_of, size_of};
use std::path::Path;

use anyhow::Result;

use crate::emit_go_constants;

pub(crate) fn emit_video_go(output: &Path) -> Result<()> {
    use asl_abi_video::*;
    let constants = [
        ("codecH264", CODEC_H264 as u64),
        ("codecHEVC", CODEC_HEVC as u64),
        ("codecVP8", CODEC_VP8 as u64),
        ("codecVP9", CODEC_VP9 as u64),
        ("codecAV1", CODEC_AV1 as u64),
        ("pixfmtNV12", PIXFMT_NV12 as u64),
        ("pixfmtP010", PIXFMT_P010 as u64),
        ("pixfmtNV12M", PIXFMT_NV12M as u64),
        ("pixfmtABGR32", PIXFMT_ABGR32 as u64),
        ("pixfmtXBGR32", PIXFMT_XBGR32 as u64),
        ("pixfmtARGB32", PIXFMT_ARGB32 as u64),
        ("pixfmtXRGB32", PIXFMT_XRGB32 as u64),
        ("codecFlag10BitP010", CODEC_FLAG_10BIT_P010 as u64),
        ("codecFlagLowLatency", CODEC_FLAG_LOW_LATENCY as u64),
        ("encCapFlagCBR", ENC_CAP_FLAG_CBR as u64),
        ("encCapFlagVBR", ENC_CAP_FLAG_VBR as u64),
        ("encCapFlagLowLatency", ENC_CAP_FLAG_LOW_LATENCY as u64),
        ("encInputKindMemfd", ENC_INPUT_KIND_MEMFD as u64),
        ("encInputKindLocalFrame", ENC_INPUT_KIND_LOCAL_FRAME as u64),
        ("encInputKindAhbPool", ENC_INPUT_KIND_AHB_POOL as u64),
        ("encBitrateModeVBR", ENC_BITRATE_MODE_VBR as u64),
        ("encBitrateModeCBR", ENC_BITRATE_MODE_CBR as u64),
        (
            "encInputFlagForceKeyframe",
            ENC_INPUT_FLAG_FORCE_KEYFRAME as u64,
        ),
        ("encInputFlagHasFence", ENC_INPUT_FLAG_HAS_FENCE as u64),
        ("encOutputFlagKeyframe", ENC_OUTPUT_FLAG_KEYFRAME as u64),
        (
            "encOutputFlagCodecConfig",
            ENC_OUTPUT_FLAG_CODEC_CONFIG as u64,
        ),
        ("encOutputFlagEOS", ENC_OUTPUT_FLAG_EOS as u64),
        ("encParamBitrate", ENC_PARAM_BITRATE as u64),
        ("encParamForceKeyframe", ENC_PARAM_FORCE_KEYFRAME as u64),
        ("encParamFPS", ENC_PARAM_FPS as u64),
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
        (
            "videoCmdAttachAhbConsumer",
            VIDEO_CMD_ATTACH_AHB_CONSUMER as u64,
        ),
        ("videoCmdLeaseFrame", VIDEO_CMD_LEASE_FRAME as u64),
        (
            "videoCmdAttachAhbProducer",
            VIDEO_CMD_ATTACH_AHB_PRODUCER as u64,
        ),
        ("videoEncCmdQueryCaps", VIDEO_ENC_CMD_QUERY_CAPS as u64),
        ("videoEncCmdCreate", VIDEO_ENC_CMD_CREATE as u64),
        (
            "videoEncCmdRegisterOutputSlot",
            VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT as u64,
        ),
        (
            "videoEncCmdRegisterCaptureSlot",
            VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT as u64,
        ),
        ("videoEncCmdQueueInput", VIDEO_ENC_CMD_QUEUE_INPUT as u64),
        (
            "videoEncCmdQueueCapture",
            VIDEO_ENC_CMD_QUEUE_CAPTURE as u64,
        ),
        ("videoEncCmdSetParams", VIDEO_ENC_CMD_SET_PARAMS as u64),
        ("videoEncCmdDrain", VIDEO_ENC_CMD_DRAIN as u64),
        ("videoEncCmdFlush", VIDEO_ENC_CMD_FLUSH as u64),
        ("videoEncCmdDestroy", VIDEO_ENC_CMD_DESTROY as u64),
        ("videoRespOK", VIDEO_RESP_OK as u64),
        ("videoRespCaps", VIDEO_RESP_CAPS as u64),
        ("videoRespPeerID", VIDEO_RESP_PEER_ID as u64),
        ("videoRespLeaseFrame", VIDEO_RESP_LEASE_FRAME as u64),
        ("videoRespEncCaps", VIDEO_RESP_ENC_CAPS as u64),
        ("videoEvtInputDone", VIDEO_EVT_INPUT_DONE as u64),
        ("videoEvtOutputReady", VIDEO_EVT_OUTPUT_READY as u64),
        ("videoEvtSourceChange", VIDEO_EVT_SOURCE_CHANGE as u64),
        ("videoEvtEOS", VIDEO_EVT_EOS as u64),
        ("videoEvtError", VIDEO_EVT_ERROR as u64),
        ("videoEncEvtInputDone", VIDEO_ENC_EVT_INPUT_DONE as u64),
        ("videoEncEvtOutputReady", VIDEO_ENC_EVT_OUTPUT_READY as u64),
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
        // Wire struct sizes.
        ("videoMsgHdrSize", size_of::<VideoMsgHeader>() as u64),
        ("videoRespOKSize", size_of::<VideoRespOk>() as u64),
        (
            "videoRespCapsHdrSize",
            size_of::<VideoRespCapsHeader>() as u64,
        ),
        ("videoCodecCapSize", size_of::<VideoCodecCapWire>() as u64),
        ("videoEncCapSize", size_of::<VideoEncCapWire>() as u64),
        ("videoCreateReqSize", size_of::<VideoCreateReq>() as u64),
        (
            "videoQueueInputReqSize",
            size_of::<VideoQueueInputReq>() as u64,
        ),
        ("videoSlotReqSize", size_of::<VideoSlotReq>() as u64),
        ("videoRespPeerIDSize", size_of::<VideoRespPeerId>() as u64),
        (
            "videoLeaseFrameReqSize",
            size_of::<VideoLeaseFrameReq>() as u64,
        ),
        (
            "videoRespLeaseFrameSize",
            size_of::<VideoRespLeaseFrame>() as u64,
        ),
        (
            "videoEncCreateReqSize",
            size_of::<VideoEncCreateReq>() as u64,
        ),
        (
            "videoEncRegisterSlotReqSize",
            size_of::<VideoEncRegisterSlotReq>() as u64,
        ),
        (
            "videoEncQueueInputReqSize",
            size_of::<VideoEncQueueInputReq>() as u64,
        ),
        (
            "videoEncSetParamsReqSize",
            size_of::<VideoEncSetParamsReq>() as u64,
        ),
        (
            "videoEvtInputDoneSize",
            size_of::<VideoEvtInputDone>() as u64,
        ),
        (
            "videoEncEvtInputDoneSize",
            size_of::<VideoEncEvtInputDone>() as u64,
        ),
        (
            "videoEncEvtOutputReadySize",
            size_of::<VideoEncEvtOutputReady>() as u64,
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
        // Wire struct offsets.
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
            "videoEncCapOffCodecID",
            offset_of!(VideoEncCapWire, codec_id) as u64,
        ),
        (
            "videoEncCapOffMaxWidth",
            offset_of!(VideoEncCapWire, max_width) as u64,
        ),
        (
            "videoEncCapOffMaxHeight",
            offset_of!(VideoEncCapWire, max_height) as u64,
        ),
        (
            "videoEncCapOffMinWidth",
            offset_of!(VideoEncCapWire, min_width) as u64,
        ),
        (
            "videoEncCapOffMinHeight",
            offset_of!(VideoEncCapWire, min_height) as u64,
        ),
        (
            "videoEncCapOffWidthAlign",
            offset_of!(VideoEncCapWire, width_alignment) as u64,
        ),
        (
            "videoEncCapOffHeightAlign",
            offset_of!(VideoEncCapWire, height_alignment) as u64,
        ),
        (
            "videoEncCapOffMaxBitrate",
            offset_of!(VideoEncCapWire, max_bitrate) as u64,
        ),
        (
            "videoEncCapOffMaxFPS",
            offset_of!(VideoEncCapWire, max_fps) as u64,
        ),
        (
            "videoEncCapOffFlags",
            offset_of!(VideoEncCapWire, flags) as u64,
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
            "videoRespPeerIDOffStatus",
            offset_of!(VideoRespPeerId, status) as u64,
        ),
        (
            "videoRespPeerIDOffPeerID",
            offset_of!(VideoRespPeerId, peer_id) as u64,
        ),
        (
            "videoLeaseOffFrameHandle",
            offset_of!(VideoLeaseFrameReq, frame_handle) as u64,
        ),
        (
            "videoLeaseOffPeerID",
            offset_of!(VideoLeaseFrameReq, peer_id) as u64,
        ),
        (
            "videoRespLeaseOffStatus",
            offset_of!(VideoRespLeaseFrame, status) as u64,
        ),
        (
            "videoRespLeaseOffPoolID",
            offset_of!(VideoRespLeaseFrame, pool_id) as u64,
        ),
        (
            "videoRespLeaseOffBufID",
            offset_of!(VideoRespLeaseFrame, buf_id) as u64,
        ),
        (
            "videoRespLeaseOffGeneration",
            offset_of!(VideoRespLeaseFrame, generation) as u64,
        ),
        (
            "videoEncCreateOffCodecID",
            offset_of!(VideoEncCreateReq, codec_id) as u64,
        ),
        (
            "videoEncCreateOffPixfmt",
            offset_of!(VideoEncCreateReq, pixfmt) as u64,
        ),
        (
            "videoEncCreateOffWidth",
            offset_of!(VideoEncCreateReq, width) as u64,
        ),
        (
            "videoEncCreateOffHeight",
            offset_of!(VideoEncCreateReq, height) as u64,
        ),
        (
            "videoEncCreateOffStrideY",
            offset_of!(VideoEncCreateReq, stride_y) as u64,
        ),
        (
            "videoEncCreateOffStrideUV",
            offset_of!(VideoEncCreateReq, stride_uv) as u64,
        ),
        (
            "videoEncCreateOffUVOffset",
            offset_of!(VideoEncCreateReq, uv_offset) as u64,
        ),
        (
            "videoEncCreateOffBitrate",
            offset_of!(VideoEncCreateReq, bitrate) as u64,
        ),
        (
            "videoEncCreateOffBitrateMode",
            offset_of!(VideoEncCreateReq, bitrate_mode) as u64,
        ),
        (
            "videoEncCreateOffFPSNum",
            offset_of!(VideoEncCreateReq, fps_num) as u64,
        ),
        (
            "videoEncCreateOffFPSDen",
            offset_of!(VideoEncCreateReq, fps_den) as u64,
        ),
        (
            "videoEncCreateOffGOPSize",
            offset_of!(VideoEncCreateReq, gop_size) as u64,
        ),
        (
            "videoEncCreateOffProfile",
            offset_of!(VideoEncCreateReq, profile) as u64,
        ),
        (
            "videoEncCreateOffLevel",
            offset_of!(VideoEncCreateReq, level) as u64,
        ),
        (
            "videoEncCreateOffPrependSPSPPS",
            offset_of!(VideoEncCreateReq, prepend_sps_pps) as u64,
        ),
        (
            "videoEncCreateOffColorStd",
            offset_of!(VideoEncCreateReq, color_standard) as u64,
        ),
        (
            "videoEncCreateOffColorXfer",
            offset_of!(VideoEncCreateReq, color_transfer) as u64,
        ),
        (
            "videoEncCreateOffColorRange",
            offset_of!(VideoEncCreateReq, color_range) as u64,
        ),
        (
            "videoEncRegSlotOffIndex",
            offset_of!(VideoEncRegisterSlotReq, slot_index) as u64,
        ),
        (
            "videoEncRegSlotOffSize",
            offset_of!(VideoEncRegisterSlotReq, size) as u64,
        ),
        (
            "videoEncQueueInOffBufIndex",
            offset_of!(VideoEncQueueInputReq, buf_index) as u64,
        ),
        (
            "videoEncQueueInOffInputKind",
            offset_of!(VideoEncQueueInputReq, input_kind) as u64,
        ),
        (
            "videoEncQueueInOffLength",
            offset_of!(VideoEncQueueInputReq, length) as u64,
        ),
        (
            "videoEncQueueInOffStrideY",
            offset_of!(VideoEncQueueInputReq, stride_y) as u64,
        ),
        (
            "videoEncQueueInOffStrideUV",
            offset_of!(VideoEncQueueInputReq, stride_uv) as u64,
        ),
        (
            "videoEncQueueInOffUVOffset",
            offset_of!(VideoEncQueueInputReq, uv_offset) as u64,
        ),
        (
            "videoEncQueueInOffPixfmt",
            offset_of!(VideoEncQueueInputReq, pixfmt) as u64,
        ),
        (
            "videoEncQueueInOffFlags",
            offset_of!(VideoEncQueueInputReq, flags) as u64,
        ),
        (
            "videoEncQueueInOffPtsUs",
            offset_of!(VideoEncQueueInputReq, pts_us) as u64,
        ),
        (
            "videoEncQueueInOffLocalFrame",
            offset_of!(VideoEncQueueInputReq, local_frame_handle) as u64,
        ),
        (
            "videoEncQueueInOffPeerChannelID",
            offset_of!(VideoEncQueueInputReq, peer_channel_id) as u64,
        ),
        (
            "videoEncQueueInOffPoolID",
            offset_of!(VideoEncQueueInputReq, pool_id) as u64,
        ),
        (
            "videoEncQueueInOffBufID",
            offset_of!(VideoEncQueueInputReq, buf_id) as u64,
        ),
        (
            "videoEncQueueInOffGeneration",
            offset_of!(VideoEncQueueInputReq, generation) as u64,
        ),
        (
            "videoEncSetParamsOffMask",
            offset_of!(VideoEncSetParamsReq, mask) as u64,
        ),
        (
            "videoEncSetParamsOffBitrate",
            offset_of!(VideoEncSetParamsReq, bitrate) as u64,
        ),
        (
            "videoEncSetParamsOffForceKF",
            offset_of!(VideoEncSetParamsReq, force_keyframe) as u64,
        ),
        (
            "videoEncSetParamsOffFPSNum",
            offset_of!(VideoEncSetParamsReq, fps_num) as u64,
        ),
        (
            "videoEncSetParamsOffFPSDen",
            offset_of!(VideoEncSetParamsReq, fps_den) as u64,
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
            "videoEncEvtInDoneOffBufIndex",
            offset_of!(VideoEncEvtInputDone, buf_index) as u64,
        ),
        (
            "videoEncEvtInDoneOffStatus",
            offset_of!(VideoEncEvtInputDone, status) as u64,
        ),
        (
            "videoEncEvtInDoneOffHasFence",
            offset_of!(VideoEncEvtInputDone, has_release_fence) as u64,
        ),
        (
            "videoEncEvtOutOffCapIndex",
            offset_of!(VideoEncEvtOutputReady, cap_index) as u64,
        ),
        (
            "videoEncEvtOutOffBytesUsed",
            offset_of!(VideoEncEvtOutputReady, bytes_used) as u64,
        ),
        (
            "videoEncEvtOutOffFlags",
            offset_of!(VideoEncEvtOutputReady, flags) as u64,
        ),
        (
            "videoEncEvtOutOffPtsUs",
            offset_of!(VideoEncEvtOutputReady, pts_us) as u64,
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
            "videoEvtOutOffPoolID",
            offset_of!(VideoEvtOutputReady, pool_id) as u64,
        ),
        (
            "videoEvtOutOffBufID",
            offset_of!(VideoEvtOutputReady, buf_id) as u64,
        ),
        (
            "videoEvtOutOffGeneration",
            offset_of!(VideoEvtOutputReady, generation) as u64,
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
