//! Host unit tests for `CodecService` color metadata and D-Bus capability wire mapping.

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
fn converts_decoder_and_encoder_caps_to_wire_tuples() {
    let dec = NativeVideoCodecCap {
        codec: NativeVideoCodec::H264,
        max_width: 3840,
        max_height: 2160,
        ten_bit_p010: false,
        low_latency: true,
    };
    assert_eq!(
        dec.to_wire(),
        (CODEC_H264, 3840, 2160, CODEC_FLAG_LOW_LATENCY)
    );

    let enc = NativeVideoEncoderCap {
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
    };
    assert_eq!(
        enc.to_wire(),
        (
            CODEC_HEVC,
            3840,
            2160,
            176,
            144,
            16,
            16,
            40_000_000,
            60,
            ENC_CAP_FLAG_CBR | ENC_CAP_FLAG_VBR
        )
    );
}
