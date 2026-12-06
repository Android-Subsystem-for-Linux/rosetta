/* Internal declarations for H.264/HEVC Annex-B parameter set synthesis. */
#ifndef ASL_VAAPI_CODEC_PACK_H
#define ASL_VAAPI_CODEC_PACK_H

#include <stddef.h>
#include <stdint.h>
#include <va/va.h>
#include <va/va_dec_hevc.h>

uint32_t asl_h264_parse_slice_pps_id(const uint8_t *nalu, size_t len, uint8_t *out_nal_type);

size_t asl_h264_build_sps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferH264 *pic,
    uint32_t display_w,
    uint32_t display_h
);

size_t asl_h264_build_pps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferH264 *pic,
    const VAIQMatrixBufferH264 *iq,
    uint32_t pps_id,
    uint8_t default_l0_minus1,
    uint8_t default_l1_minus1
);

uint32_t asl_hevc_parse_slice_pps_id(const uint8_t *nalu, size_t len, uint8_t *out_nal_type);

size_t asl_hevc_build_vps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferHEVC *pic
);

size_t asl_hevc_build_sps(
    uint8_t *out,
    size_t out_cap,
    VAProfile profile,
    const VAPictureParameterBufferHEVC *pic,
    uint32_t display_w,
    uint32_t display_h
);

size_t asl_hevc_build_pps(
    uint8_t *out,
    size_t out_cap,
    const VAPictureParameterBufferHEVC *pic,
    uint32_t pps_id
);

#endif /* ASL_VAAPI_CODEC_PACK_H */
