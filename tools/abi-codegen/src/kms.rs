use std::mem::offset_of;
use std::path::Path;

use anyhow::Result;

use crate::emit_go_constants;

pub(crate) fn emit_kms_go(output: &Path) -> Result<()> {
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
        (
            "kmsWireAttachProducerRespSize",
            KMS_WIRE_ATTACH_PRODUCER_RESP_SIZE as u64,
        ),
        (
            "kmsWireImportAhbReqSize",
            KMS_WIRE_IMPORT_AHB_REQ_SIZE as u64,
        ),
        (
            "kmsWireImportAhbRespSize",
            KMS_WIRE_IMPORT_AHB_RESP_SIZE as u64,
        ),
        (
            "kmsWireReleaseAhbReqSize",
            KMS_WIRE_RELEASE_AHB_REQ_SIZE as u64,
        ),
        (
            "kmsWireAttachConsumerRespSize",
            KMS_WIRE_ATTACH_CONSUMER_RESP_SIZE as u64,
        ),
        ("kmsWireExportCbReqSize", KMS_WIRE_EXPORT_CB_REQ_SIZE as u64),
        (
            "kmsWireExportCbRespSize",
            KMS_WIRE_EXPORT_CB_RESP_SIZE as u64,
        ),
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
        ("kmsOpAttachAhbProducer", KMS_OP_ATTACH_AHB_PRODUCER as u64),
        ("kmsOpImportExternalAhb", KMS_OP_IMPORT_EXTERNAL_AHB as u64),
        (
            "kmsOpReleaseExternalAhb",
            KMS_OP_RELEASE_EXTERNAL_AHB as u64,
        ),
        ("kmsOpAttachAhbConsumer", KMS_OP_ATTACH_AHB_CONSUMER as u64),
        (
            "kmsOpExportColorBufferAhb",
            KMS_OP_EXPORT_COLOR_BUFFER_AHB as u64,
        ),
        ("kmsEventDisplayChanged", KMS_EVENT_DISPLAY_CHANGED as u64),
        ("kmsEventFlipComplete", KMS_EVENT_FLIP_COMPLETE as u64),
        ("kmsEventVBlank", KMS_EVENT_VBLANK as u64),
        ("kmsBufKindDumb", KMS_BUF_KIND_DUMB as u64),
        ("kmsBufKindVirtgpuRes", KMS_BUF_KIND_VIRTGPU_RES as u64),
        ("kmsBufKindExternalAhb", KMS_BUF_KIND_EXTERNAL_AHB as u64),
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
        (
            "kmsAttachProdRespOffPeerChannelID",
            offset_of!(KmsAttachAhbProducerResp, peer_channel_id) as u64,
        ),
        (
            "kmsImportAhbOffPeerChannelID",
            offset_of!(KmsImportExternalAhbReq, peer_channel_id) as u64,
        ),
        (
            "kmsImportAhbOffPoolID",
            offset_of!(KmsImportExternalAhbReq, pool_id) as u64,
        ),
        (
            "kmsImportAhbOffBufID",
            offset_of!(KmsImportExternalAhbReq, buf_id) as u64,
        ),
        (
            "kmsImportAhbOffGeneration",
            offset_of!(KmsImportExternalAhbReq, generation) as u64,
        ),
        (
            "kmsImportAhbOffWidth",
            offset_of!(KmsImportExternalAhbReq, width) as u64,
        ),
        (
            "kmsImportAhbOffHeight",
            offset_of!(KmsImportExternalAhbReq, height) as u64,
        ),
        (
            "kmsImportAhbOffFourcc",
            offset_of!(KmsImportExternalAhbReq, fourcc) as u64,
        ),
        (
            "kmsImportAhbOffExistingHandle",
            offset_of!(KmsImportExternalAhbReq, existing_handle) as u64,
        ),
        (
            "kmsImportAhbRespOffCbHandle",
            offset_of!(KmsImportExternalAhbResp, cb_handle) as u64,
        ),
        (
            "kmsReleaseAhbOffCbHandle",
            offset_of!(KmsReleaseExternalAhbReq, cb_handle) as u64,
        ),
        (
            "kmsAttachConsRespOffPeerID",
            offset_of!(KmsAttachAhbConsumerResp, peer_id) as u64,
        ),
        (
            "kmsExportCbReqOffPeerID",
            offset_of!(KmsExportColorBufferAhbReq, peer_id) as u64,
        ),
        (
            "kmsExportCbReqOffCbHandle",
            offset_of!(KmsExportColorBufferAhbReq, cb_handle) as u64,
        ),
        (
            "kmsExportCbReqOffHasFence",
            offset_of!(KmsExportColorBufferAhbReq, has_acquire_fence) as u64,
        ),
        (
            "kmsExportCbRespOffPoolID",
            offset_of!(KmsExportColorBufferAhbResp, pool_id) as u64,
        ),
        (
            "kmsExportCbRespOffBufID",
            offset_of!(KmsExportColorBufferAhbResp, buf_id) as u64,
        ),
        (
            "kmsExportCbRespOffGeneration",
            offset_of!(KmsExportColorBufferAhbResp, generation) as u64,
        ),
        (
            "kmsExportCbRespOffWidth",
            offset_of!(KmsExportColorBufferAhbResp, width) as u64,
        ),
        (
            "kmsExportCbRespOffHeight",
            offset_of!(KmsExportColorBufferAhbResp, height) as u64,
        ),
        (
            "kmsExportCbRespOffFourcc",
            offset_of!(KmsExportColorBufferAhbResp, fourcc) as u64,
        ),
    ];
    emit_go_constants(
        "contracts/abi/rust/kms/src/lib.rs",
        "virtgpu",
        &constants,
        output,
    )
}
