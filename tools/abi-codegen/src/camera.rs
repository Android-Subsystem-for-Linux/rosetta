use std::mem::{offset_of, size_of};
use std::path::Path;

use anyhow::Result;

use crate::emit_go_constants;

pub(crate) fn emit_camera_go(output: &Path) -> Result<()> {
    use asl_abi_camera::*;
    let constants = [
        ("camFacingBack", CAM_FACING_BACK as u64),
        ("camFacingFront", CAM_FACING_FRONT as u64),
        ("camFacingExternal", CAM_FACING_EXTERNAL as u64),
        ("camPixfmtNV12", CAM_PIXFMT_NV12 as u64),
        ("camPixfmtYU12", CAM_PIXFMT_YU12 as u64),
        ("camPixfmtYUYV", CAM_PIXFMT_YUYV as u64),
        ("camStreamModeCPUMemfd", CAM_STREAM_MODE_CPU_MEMFD as u64),
        ("camStreamModeHWAhb", CAM_STREAM_MODE_HW_AHB as u64),
        ("camCapFlagHWZeroCopy", CAM_CAP_FLAG_HW_ZERO_COPY as u64),
        ("camMaxSizes", CAM_MAX_SIZES as u64),
        ("camNameLen", CAM_NAME_LEN as u64),
        ("camCmdListCameras", CAM_CMD_LIST_CAMERAS as u64),
        (
            "camCmdAttachAhbConsumer",
            CAM_CMD_ATTACH_AHB_CONSUMER as u64,
        ),
        ("camCmdStartStream", CAM_CMD_START_STREAM as u64),
        ("camCmdRegisterSlot", CAM_CMD_REGISTER_SLOT as u64),
        ("camCmdQueueSlot", CAM_CMD_QUEUE_SLOT as u64),
        ("camCmdLeaseSlot", CAM_CMD_LEASE_SLOT as u64),
        ("camCmdStopStream", CAM_CMD_STOP_STREAM as u64),
        ("camRespOK", CAM_RESP_OK as u64),
        ("camRespCameras", CAM_RESP_CAMERAS as u64),
        ("camRespPeerID", CAM_RESP_PEER_ID as u64),
        ("camRespLease", CAM_RESP_LEASE as u64),
        ("camEvtFrameReady", CAM_EVT_FRAME_READY as u64),
        ("camEvtError", CAM_EVT_ERROR as u64),
        // Struct sizes.
        ("camMsgHdrSize", size_of::<CamMsgHeader>() as u64),
        ("camRespOKSize", size_of::<CamRespOk>() as u64),
        ("camRespListHdrSize", size_of::<CamRespListHeader>() as u64),
        ("camSizeWireSize", size_of::<CamSizeWire>() as u64),
        ("camDeviceInfoSize", size_of::<CamDeviceInfoWire>() as u64),
        ("camRespPeerIDSize", size_of::<CamRespPeerId>() as u64),
        (
            "camStartStreamReqSize",
            size_of::<CamStartStreamReq>() as u64,
        ),
        (
            "camRegisterSlotReqSize",
            size_of::<CamRegisterSlotReq>() as u64,
        ),
        ("camSlotReqSize", size_of::<CamSlotReq>() as u64),
        ("camLeaseSlotReqSize", size_of::<CamLeaseSlotReq>() as u64),
        ("camRespLeaseSize", size_of::<CamRespLease>() as u64),
        ("camEvtFrameReadySize", size_of::<CamEvtFrameReady>() as u64),
        ("camEvtErrorSize", size_of::<CamEvtError>() as u64),
        // Field offsets.
        ("camOffOpcode", offset_of!(CamMsgHeader, opcode) as u64),
        ("camOffSeq", offset_of!(CamMsgHeader, seq) as u64),
        ("camRespOKOffStatus", offset_of!(CamRespOk, status) as u64),
        (
            "camRespListOffCount",
            offset_of!(CamRespListHeader, count) as u64,
        ),
        ("camSizeOffWidth", offset_of!(CamSizeWire, width) as u64),
        ("camSizeOffHeight", offset_of!(CamSizeWire, height) as u64),
        ("camSizeOffMaxFPS", offset_of!(CamSizeWire, max_fps) as u64),
        (
            "camDevOffCameraIndex",
            offset_of!(CamDeviceInfoWire, camera_index) as u64,
        ),
        (
            "camDevOffFacing",
            offset_of!(CamDeviceInfoWire, facing) as u64,
        ),
        (
            "camDevOffOrientation",
            offset_of!(CamDeviceInfoWire, sensor_orientation) as u64,
        ),
        (
            "camDevOffMaxWidth",
            offset_of!(CamDeviceInfoWire, max_width) as u64,
        ),
        (
            "camDevOffMaxHeight",
            offset_of!(CamDeviceInfoWire, max_height) as u64,
        ),
        (
            "camDevOffMinWidth",
            offset_of!(CamDeviceInfoWire, min_width) as u64,
        ),
        (
            "camDevOffMinHeight",
            offset_of!(CamDeviceInfoWire, min_height) as u64,
        ),
        (
            "camDevOffNumSizes",
            offset_of!(CamDeviceInfoWire, num_sizes) as u64,
        ),
        (
            "camDevOffFlags",
            offset_of!(CamDeviceInfoWire, flags) as u64,
        ),
        ("camDevOffName", offset_of!(CamDeviceInfoWire, name) as u64),
        (
            "camDevOffSizes",
            offset_of!(CamDeviceInfoWire, sizes) as u64,
        ),
        (
            "camRespPeerIDOffStatus",
            offset_of!(CamRespPeerId, status) as u64,
        ),
        (
            "camRespPeerIDOffPeerID",
            offset_of!(CamRespPeerId, peer_id) as u64,
        ),
        (
            "camStartOffCameraIndex",
            offset_of!(CamStartStreamReq, camera_index) as u64,
        ),
        (
            "camStartOffMode",
            offset_of!(CamStartStreamReq, mode) as u64,
        ),
        (
            "camStartOffPixfmt",
            offset_of!(CamStartStreamReq, pixfmt) as u64,
        ),
        (
            "camStartOffWidth",
            offset_of!(CamStartStreamReq, width) as u64,
        ),
        (
            "camStartOffHeight",
            offset_of!(CamStartStreamReq, height) as u64,
        ),
        ("camStartOffFPS", offset_of!(CamStartStreamReq, fps) as u64),
        (
            "camStartOffNumSlots",
            offset_of!(CamStartStreamReq, num_slots) as u64,
        ),
        (
            "camRegSlotOffIndex",
            offset_of!(CamRegisterSlotReq, slot_index) as u64,
        ),
        (
            "camRegSlotOffSize",
            offset_of!(CamRegisterSlotReq, size) as u64,
        ),
        ("camSlotOffIndex", offset_of!(CamSlotReq, slot_index) as u64),
        (
            "camLeaseOffSlotIndex",
            offset_of!(CamLeaseSlotReq, slot_index) as u64,
        ),
        (
            "camLeaseOffPeerID",
            offset_of!(CamLeaseSlotReq, peer_id) as u64,
        ),
        (
            "camRespLeaseOffStatus",
            offset_of!(CamRespLease, status) as u64,
        ),
        (
            "camRespLeaseOffPoolID",
            offset_of!(CamRespLease, pool_id) as u64,
        ),
        (
            "camRespLeaseOffBufID",
            offset_of!(CamRespLease, buf_id) as u64,
        ),
        (
            "camRespLeaseOffGeneration",
            offset_of!(CamRespLease, generation) as u64,
        ),
        (
            "camRespLeaseOffWidth",
            offset_of!(CamRespLease, width) as u64,
        ),
        (
            "camRespLeaseOffHeight",
            offset_of!(CamRespLease, height) as u64,
        ),
        (
            "camEvtFrameOffSlotIndex",
            offset_of!(CamEvtFrameReady, slot_index) as u64,
        ),
        (
            "camEvtFrameOffBytesUsed",
            offset_of!(CamEvtFrameReady, bytes_used) as u64,
        ),
        (
            "camEvtFrameOffWidth",
            offset_of!(CamEvtFrameReady, width) as u64,
        ),
        (
            "camEvtFrameOffHeight",
            offset_of!(CamEvtFrameReady, height) as u64,
        ),
        (
            "camEvtFrameOffStrideY",
            offset_of!(CamEvtFrameReady, stride_y) as u64,
        ),
        (
            "camEvtFrameOffStrideUV",
            offset_of!(CamEvtFrameReady, stride_uv) as u64,
        ),
        (
            "camEvtFrameOffUVOffset",
            offset_of!(CamEvtFrameReady, uv_offset) as u64,
        ),
        (
            "camEvtFrameOffSequence",
            offset_of!(CamEvtFrameReady, sequence) as u64,
        ),
        (
            "camEvtFrameOffTimestampNs",
            offset_of!(CamEvtFrameReady, timestamp_ns) as u64,
        ),
        (
            "camEvtFrameOffPoolID",
            offset_of!(CamEvtFrameReady, pool_id) as u64,
        ),
        (
            "camEvtFrameOffBufID",
            offset_of!(CamEvtFrameReady, buf_id) as u64,
        ),
        (
            "camEvtFrameOffGeneration",
            offset_of!(CamEvtFrameReady, generation) as u64,
        ),
        (
            "camEvtFrameOffHasFence",
            offset_of!(CamEvtFrameReady, has_fence) as u64,
        ),
        ("camEvtErrOffErrno", offset_of!(CamEvtError, errno) as u64),
    ];
    emit_go_constants(
        "contracts/abi/camera/src/lib.rs",
        "v4l2",
        &constants,
        output,
    )
}
