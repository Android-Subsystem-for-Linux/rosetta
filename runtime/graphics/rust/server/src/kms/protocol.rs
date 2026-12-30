//! Wire protocol shared between Sentry's virtual DRM/KMS driver (`/dev/dri/card0`)
//! and host `GraphicsService`'s `KmsServer` (`<socketDir>/kms`, `AF_UNIX` + `SOCK_SEQPACKET`).
//!
//! All opcodes, flags, limits, and struct layouts are single-sourced from `//contracts/abi/rust/kms`.

use zerocopy::{FromBytes, IntoBytes};

pub use asl_abi_kms::{
    KMS_BLEND_COVERAGE, KMS_BLEND_NONE, KMS_BLEND_PREMULTIPLIED, KMS_BUF_KIND_DUMB,
    KMS_BUF_KIND_EXTERNAL_AHB, KMS_BUF_KIND_VIRTGPU_RES, KMS_COMMIT_FLAG_ALLOW_MODESET,
    KMS_COMMIT_FLAG_TEST_ONLY, KMS_COMMIT_FLAG_WANT_FLIP_EVENT, KMS_DISPLAY_FLAG_ATTACHED,
    KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE, KMS_EVENT_DISPLAY_CHANGED, KMS_EVENT_FLIP_COMPLETE,
    KMS_EVENT_VBLANK, KMS_NUM_PLANES, KMS_OP_ADD_FB, KMS_OP_ATOMIC_COMMIT,
    KMS_OP_ATTACH_AHB_CONSUMER, KMS_OP_ATTACH_AHB_PRODUCER, KMS_OP_DIRTY_FB,
    KMS_OP_EXPORT_COLOR_BUFFER_AHB, KMS_OP_GET_DISPLAY_INFO, KMS_OP_IMPORT_EXTERNAL_AHB,
    KMS_OP_RELEASE_EXTERNAL_AHB, KMS_OP_RM_FB, KMS_OP_WAIT_VBLANK, KMS_WIRE_ADD_FB_SIZE,
    KMS_WIRE_ATTACH_CONSUMER_RESP_SIZE, KMS_WIRE_ATTACH_PRODUCER_RESP_SIZE, KMS_WIRE_COMMIT_HDR,
    KMS_WIRE_DIRTY_FB_HDR, KMS_WIRE_DISPLAY_INFO_HDR, KMS_WIRE_EXPORT_CB_REQ_SIZE,
    KMS_WIRE_EXPORT_CB_RESP_SIZE, KMS_WIRE_FLIP_EVENT_SIZE, KMS_WIRE_HEADER_SIZE,
    KMS_WIRE_IMPORT_AHB_REQ_SIZE, KMS_WIRE_IMPORT_AHB_RESP_SIZE, KMS_WIRE_MAX_RECTS,
    KMS_WIRE_MAX_RECV, KMS_WIRE_PLANE_SIZE, KMS_WIRE_RECT_SIZE, KMS_WIRE_RELEASE_AHB_REQ_SIZE,
    KMS_WIRE_VBLANK_EVENT_SIZE, KmsAddFb as AddFbRequest, KmsAttachAhbConsumerResp,
    KmsAttachAhbProducerResp, KmsCommitHeader, KmsDirtyFbHeader, KmsDisplayInfoHeader,
    KmsExportColorBufferAhbReq, KmsExportColorBufferAhbResp, KmsFlipCompleteEvent,
    KmsImportExternalAhbReq, KmsImportExternalAhbResp, KmsPlane, KmsRect as KmsWireRect,
    KmsReleaseExternalAhbReq, KmsVBlankEvent, KmsWireHeader as KmsHeader,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmsDisplayInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub mm_width: u32,
    pub mm_height: u32,
    pub generation: u32,
    pub attached: bool,
    pub output_manager_active: bool,
    pub formats: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmsWirePlane {
    pub plane_idx: u32,
    pub fb_id: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub crtc_x: i32,
    pub crtc_y: i32,
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub alpha: u32,
    pub blend_mode: u32,
    pub fence_idx: i32,
    pub damage: Vec<KmsWireRect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtomicCommitRequest {
    pub commit_id: u64,
    pub active: bool,
    pub flags: u32,
    pub planes: Vec<KmsWirePlane>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyFbRequest {
    pub fb_id: u32,
    pub rects: Vec<KmsWireRect>,
}

pub fn decode_header(pkt: &[u8]) -> Option<(KmsHeader, &[u8])> {
    let (hdr, rest) = KmsHeader::read_from_prefix(pkt).ok()?;
    let payload = rest.get(..hdr.payload_len as usize)?;
    Some((hdr, payload))
}

pub fn encode_packet(op: u32, req_id: u32, flags: u32, payload: &[u8]) -> Vec<u8> {
    let hdr = KmsHeader {
        op,
        req_id,
        flags,
        payload_len: payload.len() as u32,
    };
    let mut out = Vec::with_capacity(KMS_WIRE_HEADER_SIZE + payload.len());
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn encode_display_info_payload(info: &KmsDisplayInfo) -> Vec<u8> {
    let mut flags = 0u32;
    if info.attached {
        flags |= KMS_DISPLAY_FLAG_ATTACHED;
    }
    if info.output_manager_active {
        flags |= KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE;
    }
    let hdr = KmsDisplayInfoHeader {
        width: info.width,
        height: info.height,
        refresh_mhz: info.refresh_mhz,
        mm_width: info.mm_width,
        mm_height: info.mm_height,
        generation: info.generation,
        flags,
        num_formats: info.formats.len() as u32,
    };
    let mut out = Vec::with_capacity(KMS_WIRE_DISPLAY_INFO_HDR + info.formats.len() * 4);
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(info.formats.as_bytes());
    out
}

pub fn encode_event_display_changed(info: &KmsDisplayInfo) -> Vec<u8> {
    let payload = encode_display_info_payload(info);
    encode_packet(KMS_EVENT_DISPLAY_CHANGED, 0, 0, &payload)
}

pub fn encode_event_flip_complete(commit_id: u64, seq: u64, ts_ns: i64) -> Vec<u8> {
    let ev = KmsFlipCompleteEvent {
        commit_id,
        seq,
        ts_ns,
    };
    encode_packet(KMS_EVENT_FLIP_COMPLETE, 0, 0, ev.as_bytes())
}

pub fn encode_event_vblank(seq: u64, ts_ns: i64) -> Vec<u8> {
    let ev = KmsVBlankEvent { seq, ts_ns };
    encode_packet(KMS_EVENT_VBLANK, 0, 0, ev.as_bytes())
}

pub fn decode_add_fb(payload: &[u8]) -> Option<AddFbRequest> {
    let (req, _) = AddFbRequest::read_from_prefix(payload).ok()?;
    Some(req)
}

pub fn decode_rm_fb(payload: &[u8]) -> Option<u32> {
    let (fb_id, _) = u32::read_from_prefix(payload).ok()?;
    Some(fb_id)
}

pub fn decode_wait_vblank(payload: &[u8]) -> Option<u64> {
    let (target_seq, _) = u64::read_from_prefix(payload).ok()?;
    Some(target_seq)
}

pub fn decode_atomic_commit(payload: &[u8]) -> Option<AtomicCommitRequest> {
    let (hdr, rest) = KmsCommitHeader::read_from_prefix(payload).ok()?;
    let num_planes = hdr.num_planes as usize;
    let total_rects = hdr.total_rects as usize;
    if num_planes > KMS_NUM_PLANES || total_rects > KMS_WIRE_MAX_RECTS {
        return None;
    }
    let planes_bytes = num_planes.checked_mul(KMS_WIRE_PLANE_SIZE)?;
    let rects_bytes = total_rects.checked_mul(KMS_WIRE_RECT_SIZE)?;
    let (mut plane_buf, after_planes) = rest.split_at_checked(planes_bytes)?;
    let mut rect_buf = after_planes.get(..rects_bytes)?;

    let mut planes = Vec::with_capacity(num_planes);
    for _ in 0..num_planes {
        let (p, next_planes) = KmsPlane::read_from_prefix(plane_buf).ok()?;
        plane_buf = next_planes;
        let damage_count = p.damage_count as usize;
        let mut damage = Vec::with_capacity(damage_count);
        for _ in 0..damage_count {
            let (rect, next_rects) = KmsWireRect::read_from_prefix(rect_buf).ok()?;
            rect_buf = next_rects;
            damage.push(rect);
        }
        planes.push(KmsWirePlane {
            plane_idx: p.plane_idx,
            fb_id: p.fb_id,
            src_x: p.src_x,
            src_y: p.src_y,
            src_w: p.src_w,
            src_h: p.src_h,
            crtc_x: p.crtc_x,
            crtc_y: p.crtc_y,
            crtc_w: p.crtc_w,
            crtc_h: p.crtc_h,
            hotspot_x: p.hotspot_x,
            hotspot_y: p.hotspot_y,
            alpha: p.alpha,
            blend_mode: p.blend_mode,
            fence_idx: p.fence_idx,
            damage,
        });
    }
    Some(AtomicCommitRequest {
        commit_id: hdr.commit_id,
        active: hdr.active != 0,
        flags: hdr.flags,
        planes,
    })
}

pub fn decode_dirty_fb(payload: &[u8]) -> Option<DirtyFbRequest> {
    let (hdr, mut rest) = KmsDirtyFbHeader::read_from_prefix(payload).ok()?;
    let num_rects = hdr.num_rects as usize;
    if num_rects > KMS_WIRE_MAX_RECTS {
        return None;
    }
    let mut rects = Vec::with_capacity(num_rects);
    for _ in 0..num_rects {
        let (rect, next) = KmsWireRect::read_from_prefix(rest).ok()?;
        rest = next;
        rects.push(rect);
    }
    Some(DirtyFbRequest {
        fb_id: hdr.fb_id,
        rects,
    })
}

pub fn decode_import_external_ahb(payload: &[u8]) -> Option<KmsImportExternalAhbReq> {
    let (req, _) = KmsImportExternalAhbReq::read_from_prefix(payload).ok()?;
    Some(req)
}

pub fn decode_release_external_ahb(payload: &[u8]) -> Option<KmsReleaseExternalAhbReq> {
    let (req, _) = KmsReleaseExternalAhbReq::read_from_prefix(payload).ok()?;
    Some(req)
}

pub fn decode_export_color_buffer_ahb(payload: &[u8]) -> Option<KmsExportColorBufferAhbReq> {
    let (req, _) = KmsExportColorBufferAhbReq::read_from_prefix(payload).ok()?;
    Some(req)
}

pub fn encode_attach_ahb_producer_resp(peer_channel_id: u64) -> Vec<u8> {
    KmsAttachAhbProducerResp { peer_channel_id }
        .as_bytes()
        .to_vec()
}

pub fn encode_import_external_ahb_resp(cb_handle: u32) -> Vec<u8> {
    KmsImportExternalAhbResp {
        cb_handle,
        reserved: 0,
    }
    .as_bytes()
    .to_vec()
}

pub fn encode_attach_ahb_consumer_resp(peer_id: u64) -> Vec<u8> {
    KmsAttachAhbConsumerResp { peer_id }.as_bytes().to_vec()
}

pub fn encode_export_color_buffer_ahb_resp(exp: crate::bridge::ExportedColorBufferAhb) -> Vec<u8> {
    KmsExportColorBufferAhbResp {
        pool_id: exp.pool_id,
        buf_id: exp.buf_id,
        generation: exp.generation,
        width: exp.width,
        height: exp.height,
        fourcc: exp.fourcc,
        reserved: 0,
    }
    .as_bytes()
    .to_vec()
}
