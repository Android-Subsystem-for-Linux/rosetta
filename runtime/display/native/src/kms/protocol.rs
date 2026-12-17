//! Wire protocol shared between Sentry's virtual DRM/KMS driver (`/dev/dri/card0`)
//! and host `DisplayTrade`'s `KmsServer` (`<socketDir>/kms`, `AF_UNIX` + `SOCK_SEQPACKET`).

pub const KMS_WIRE_HEADER_SIZE: usize = 16;
pub const KMS_WIRE_COMMIT_HDR: usize = 24;
pub const KMS_WIRE_PLANE_SIZE: usize = 64;
pub const KMS_WIRE_RECT_SIZE: usize = 16;
pub const KMS_WIRE_MAX_RECV: usize = 16_384;
pub const KMS_NUM_PLANES: usize = 4;

// Client -> Host RPC opcodes.
pub const KMS_OP_GET_DISPLAY_INFO: u32 = 1;
pub const KMS_OP_ADD_FB: u32 = 2;
pub const KMS_OP_RM_FB: u32 = 3;
pub const KMS_OP_ATOMIC_COMMIT: u32 = 4;
pub const KMS_OP_WAIT_VBLANK: u32 = 5;
pub const KMS_OP_DIRTY_FB: u32 = 6;

// Host -> Client async event opcodes (req_id == 0).
pub const KMS_EVENT_DISPLAY_CHANGED: u32 = 101;
pub const KMS_EVENT_FLIP_COMPLETE: u32 = 102;
pub const KMS_EVENT_VBLANK: u32 = 103;

// Buffer kinds for `KMS_OP_ADD_FB`.
pub const KMS_BUF_KIND_DUMB: u32 = 0;
pub const KMS_BUF_KIND_VIRTGPU_RES: u32 = 1;
pub const KMS_BUF_KIND_VIDEO_FRAME: u32 = 2;

// Commit flags for `KMS_OP_ATOMIC_COMMIT`.
pub const KMS_COMMIT_FLAG_TEST_ONLY: u32 = 1 << 0;
pub const KMS_COMMIT_FLAG_ALLOW_MODESET: u32 = 1 << 1;
pub const KMS_COMMIT_FLAG_WANT_FLIP_EVENT: u32 = 1 << 2;

// Display flags packed in `KmsDisplayInfo` wire payload offset 24.
pub const KMS_DISPLAY_FLAG_ATTACHED: u32 = 1 << 0;
pub const KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE: u32 = 1 << 1;

// DRM plane pixel blend modes matching `kms_abi.go` (`propPlanePixelBlendMode`).
pub const KMS_BLEND_NONE: u32 = 0;
pub const KMS_BLEND_PREMULTIPLIED: u32 = 1;
pub const KMS_BLEND_COVERAGE: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmsHeader {
    pub op: u32,
    pub req_id: u32,
    pub flags: u32,
    pub payload_len: u32,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddFbRequest {
    pub fb_id: u32,
    pub buf_kind: u32,
    pub res_handle: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub pitch: u32,
    pub offset: u32,
    pub modifier: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmsWireRect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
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

pub fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub fn read_i32(buf: &[u8], off: usize) -> Option<i32> {
    read_u32(buf, off).map(|v| v as i32)
}

pub fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

pub fn decode_header(pkt: &[u8]) -> Option<(KmsHeader, &[u8])> {
    if pkt.len() < KMS_WIRE_HEADER_SIZE {
        return None;
    }
    let hdr = KmsHeader {
        op: read_u32(pkt, 0)?,
        req_id: read_u32(pkt, 4)?,
        flags: read_u32(pkt, 8)?,
        payload_len: read_u32(pkt, 12)?,
    };
    let end = KMS_WIRE_HEADER_SIZE.checked_add(hdr.payload_len as usize)?;
    let payload = pkt.get(KMS_WIRE_HEADER_SIZE..end)?;
    Some((hdr, payload))
}

pub fn encode_packet(op: u32, req_id: u32, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(KMS_WIRE_HEADER_SIZE + payload.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&req_id.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn encode_display_info_payload(info: &KmsDisplayInfo) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + info.formats.len() * 4);
    out.extend_from_slice(&info.width.to_le_bytes());
    out.extend_from_slice(&info.height.to_le_bytes());
    out.extend_from_slice(&info.refresh_mhz.to_le_bytes());
    out.extend_from_slice(&info.mm_width.to_le_bytes());
    out.extend_from_slice(&info.mm_height.to_le_bytes());
    out.extend_from_slice(&info.generation.to_le_bytes());
    let mut flags = 0u32;
    if info.attached {
        flags |= KMS_DISPLAY_FLAG_ATTACHED;
    }
    if info.output_manager_active {
        flags |= KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE;
    }
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&(info.formats.len() as u32).to_le_bytes());
    for &fourcc in &info.formats {
        out.extend_from_slice(&fourcc.to_le_bytes());
    }
    out
}

pub fn encode_event_display_changed(info: &KmsDisplayInfo) -> Vec<u8> {
    let payload = encode_display_info_payload(info);
    encode_packet(KMS_EVENT_DISPLAY_CHANGED, 0, 0, &payload)
}

pub fn encode_event_flip_complete(commit_id: u64, seq: u64, ts_ns: i64) -> Vec<u8> {
    let mut payload = [0u8; 24];
    payload[0..8].copy_from_slice(&commit_id.to_le_bytes());
    payload[8..16].copy_from_slice(&seq.to_le_bytes());
    payload[16..24].copy_from_slice(&ts_ns.to_le_bytes());
    encode_packet(KMS_EVENT_FLIP_COMPLETE, 0, 0, &payload)
}

pub fn encode_event_vblank(seq: u64, ts_ns: i64) -> Vec<u8> {
    let mut payload = [0u8; 16];
    payload[0..8].copy_from_slice(&seq.to_le_bytes());
    payload[8..16].copy_from_slice(&ts_ns.to_le_bytes());
    encode_packet(KMS_EVENT_VBLANK, 0, 0, &payload)
}

pub fn decode_add_fb(payload: &[u8]) -> Option<AddFbRequest> {
    if payload.len() < 40 {
        return None;
    }
    Some(AddFbRequest {
        fb_id: read_u32(payload, 0)?,
        buf_kind: read_u32(payload, 4)?,
        res_handle: read_u32(payload, 8)?,
        width: read_u32(payload, 12)?,
        height: read_u32(payload, 16)?,
        fourcc: read_u32(payload, 20)?,
        pitch: read_u32(payload, 24)?,
        offset: read_u32(payload, 28)?,
        modifier: read_u64(payload, 32)?,
    })
}

pub fn decode_rm_fb(payload: &[u8]) -> Option<u32> {
    read_u32(payload, 0)
}

pub fn decode_wait_vblank(payload: &[u8]) -> Option<u64> {
    read_u64(payload, 0)
}

pub fn decode_atomic_commit(payload: &[u8]) -> Option<AtomicCommitRequest> {
    if payload.len() < KMS_WIRE_COMMIT_HDR {
        return None;
    }
    let commit_id = read_u64(payload, 0)?;
    let active = read_u32(payload, 8)? != 0;
    let flags = read_u32(payload, 12)?;
    let num_planes = read_u32(payload, 16)? as usize;
    let total_rects = read_u32(payload, 20)? as usize;
    if num_planes > KMS_NUM_PLANES || total_rects > 256 {
        return None;
    }
    let rects_base =
        KMS_WIRE_COMMIT_HDR.checked_add(num_planes.checked_mul(KMS_WIRE_PLANE_SIZE)?)?;
    let total_len = rects_base.checked_add(total_rects.checked_mul(KMS_WIRE_RECT_SIZE)?)?;
    if payload.len() < total_len {
        return None;
    }

    let mut planes = Vec::with_capacity(num_planes);
    let mut rect_cursor = rects_base;
    let mut rect_count_sum = 0usize;
    for i in 0..num_planes {
        let off = KMS_WIRE_COMMIT_HDR + i * KMS_WIRE_PLANE_SIZE;
        let damage_count = read_u32(payload, off + 60)? as usize;
        rect_count_sum = rect_count_sum.checked_add(damage_count)?;
        if rect_count_sum > total_rects {
            return None;
        }
        let mut damage = Vec::with_capacity(damage_count);
        for _ in 0..damage_count {
            damage.push(KmsWireRect {
                x1: read_i32(payload, rect_cursor)?,
                y1: read_i32(payload, rect_cursor + 4)?,
                x2: read_i32(payload, rect_cursor + 8)?,
                y2: read_i32(payload, rect_cursor + 12)?,
            });
            rect_cursor += KMS_WIRE_RECT_SIZE;
        }
        planes.push(KmsWirePlane {
            plane_idx: read_u32(payload, off)?,
            fb_id: read_u32(payload, off + 4)?,
            src_x: read_u32(payload, off + 8)?,
            src_y: read_u32(payload, off + 12)?,
            src_w: read_u32(payload, off + 16)?,
            src_h: read_u32(payload, off + 20)?,
            crtc_x: read_i32(payload, off + 24)?,
            crtc_y: read_i32(payload, off + 28)?,
            crtc_w: read_u32(payload, off + 32)?,
            crtc_h: read_u32(payload, off + 36)?,
            hotspot_x: read_i32(payload, off + 40)?,
            hotspot_y: read_i32(payload, off + 44)?,
            alpha: read_u32(payload, off + 48)?,
            blend_mode: read_u32(payload, off + 52)?,
            fence_idx: read_i32(payload, off + 56)?,
            damage,
        });
    }
    Some(AtomicCommitRequest {
        commit_id,
        active,
        flags,
        planes,
    })
}

pub fn decode_dirty_fb(payload: &[u8]) -> Option<DirtyFbRequest> {
    if payload.len() < 8 {
        return None;
    }
    let fb_id = read_u32(payload, 0)?;
    let num_rects = read_u32(payload, 4)? as usize;
    if num_rects > 256 {
        return None;
    }
    let needed = 8usize.checked_add(num_rects.checked_mul(KMS_WIRE_RECT_SIZE)?)?;
    if payload.len() < needed {
        return None;
    }
    let mut rects = Vec::with_capacity(num_rects);
    for i in 0..num_rects {
        let off = 8 + i * KMS_WIRE_RECT_SIZE;
        rects.push(KmsWireRect {
            x1: read_i32(payload, off)?,
            y1: read_i32(payload, off + 4)?,
            x2: read_i32(payload, off + 8)?,
            y2: read_i32(payload, off + 12)?,
        });
    }
    Some(DirtyFbRequest { fb_id, rects })
}
