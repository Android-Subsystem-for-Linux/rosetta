//! Host unit tests for `CodecTrade` wire protocol encoders and color metadata conversion.

use zerocopy::FromBytes;

use super::*;

#[test]
fn maps_color_meta_to_dataspace_and_color_matrix() {
    let bt709_limited = ColorMeta {
        standard: COLOR_STANDARD_BT709,
        transfer: COLOR_TRANSFER_SDR_VIDEO,
        range: COLOR_RANGE_LIMITED,
    };
    assert_eq!(
        bt709_limited.to_android_dataspace(1920, 1080),
        STANDARD_BT709 | TRANSFER_SMPTE_170M | RANGE_LIMITED
    );
    assert_eq!(
        bt709_limited.to_color_matrix(1920, 1080),
        ColorMatrix::Bt709Limited
    );

    let bt601_full = ColorMeta {
        standard: COLOR_STANDARD_BT601_NTSC,
        transfer: COLOR_TRANSFER_SDR_VIDEO,
        range: COLOR_RANGE_FULL,
    };
    assert_eq!(bt601_full.to_color_matrix(640, 480), ColorMatrix::Bt601Full);

    assert_eq!(
        ColorMeta::default().to_color_matrix(1920, 1080),
        ColorMatrix::Bt709Limited
    );
    assert_eq!(
        ColorMeta::default().to_color_matrix(640, 480),
        ColorMatrix::Bt601Limited
    );
}

#[test]
fn encodes_decoder_and_encoder_caps() {
    let dec_caps = [NativeVideoCodecCap {
        codec: NativeVideoCodec::H264,
        max_width: 3840,
        max_height: 2160,
        ten_bit_p010: false,
        low_latency: true,
    }];
    let raw_caps = encode_resp_caps(3, &dec_caps);
    assert_eq!(raw_caps.len(), 16 + 16);
    let (hdr, rest) = VideoRespCapsHeader::read_from_prefix(&raw_caps).unwrap();
    assert_eq!((hdr.opcode, hdr.seq, hdr.count), (VIDEO_RESP_CAPS, 3, 1));
    let (cap0, _) = VideoCodecCapWire::read_from_prefix(rest).unwrap();
    assert_eq!(
        (cap0.codec_id, cap0.flags),
        (CODEC_H264, CODEC_FLAG_LOW_LATENCY)
    );

    let enc_caps = [NativeVideoEncoderCap {
        codec: NativeVideoCodec::Hevc,
        codec_name: "c2.qti.hevc.encoder".to_owned(),
        min_width: 176,
        max_width: 3840,
        min_height: 144,
        max_height: 2160,
        width_alignment: 16,
        height_alignment: 16,
        max_bitrate: 40_000_000,
        max_fps: 60,
        cbr_supported: true,
        vbr_supported: true,
        low_latency: false,
    }];
    let raw_enc = encode_resp_enc_caps(9, &enc_caps);
    assert_eq!(raw_enc.len(), 16 + 40);
    let (ehdr, erest) = VideoRespCapsHeader::read_from_prefix(&raw_enc).unwrap();
    assert_eq!(
        (ehdr.opcode, ehdr.seq, ehdr.count),
        (VIDEO_RESP_ENC_CAPS, 9, 1)
    );
    let (ecap, _) = VideoEncCapWire::read_from_prefix(erest).unwrap();
    assert_eq!(
        (
            ecap.codec_id,
            ecap.min_width,
            ecap.width_alignment,
            ecap.max_fps,
            ecap.flags
        ),
        (CODEC_HEVC, 176, 16, 60, ENC_CAP_FLAG_CBR | ENC_CAP_FLAG_VBR)
    );
}

#[test]
fn encodes_output_ready_and_ahb_lease_messages() {
    let out = encode_evt_output_ready(&OutputReadyPayload {
        cap_index: 2,
        frame_handle: 0xC000_0005,
        width: 1920,
        height: 1080,
        stride_y: 1920,
        stride_uv: 1920,
        uv_offset: 1920 * 1080,
        fourcc: FOURCC_NV12,
        pts_us: 66_666,
        flags: VIDEO_INPUT_FLAG_KEYFRAME,
        crop_left: 0,
        crop_top: 0,
        crop_width: 1920,
        crop_height: 1080,
        color: ColorMeta::default(),
        has_fence: true,
        pool_id: 7,
        buf_id: 11,
        generation: 42,
    });
    assert_eq!(out.len(), 112);
    let (wire, _) = VideoEvtOutputReady::read_from_prefix(&out).unwrap();
    assert_eq!(
        (
            wire.frame_handle,
            wire.pool_id,
            wire.buf_id,
            wire.generation,
            wire.has_fence
        ),
        (0xC000_0005, 7, 11, 42, 1)
    );

    let peer = encode_resp_peer_id(12, 0, 99);
    assert_eq!(peer.len(), 24);
    let (pwire, _) = VideoRespPeerId::read_from_prefix(&peer).unwrap();
    assert_eq!(
        (pwire.opcode, pwire.seq, pwire.status, pwire.peer_id),
        (VIDEO_RESP_PEER_ID, 12, 0, 99)
    );

    let lease = encode_resp_lease_frame(13, 0, 7, 11, 42);
    assert_eq!(lease.len(), 40);
    let (lwire, _) = VideoRespLeaseFrame::read_from_prefix(&lease).unwrap();
    assert_eq!((lwire.pool_id, lwire.buf_id, lwire.generation), (7, 11, 42));
}

#[test]
fn encodes_encoder_input_and_output_events() {
    let enc_in = encode_enc_evt_input_done(4, 0, true);
    assert_eq!(enc_in.len(), 24);
    let (eiwire, _) = VideoEncEvtInputDone::read_from_prefix(&enc_in).unwrap();
    assert_eq!(
        (eiwire.buf_index, eiwire.status, eiwire.has_release_fence),
        (4, 0, 1)
    );

    let enc_out = encode_enc_evt_output_ready(1, 8192, ENC_OUTPUT_FLAG_KEYFRAME, 33_333);
    assert_eq!(enc_out.len(), 32);
    let (eowire, _) = VideoEncEvtOutputReady::read_from_prefix(&enc_out).unwrap();
    assert_eq!(
        (
            eowire.cap_index,
            eowire.bytes_used,
            eowire.flags,
            eowire.pts_us
        ),
        (1, 8192, ENC_OUTPUT_FLAG_KEYFRAME, 33_333)
    );
}
