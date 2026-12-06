/* Host unit test for VA-API Exp-Golomb RBSP writer/reader & Annex-B EBSP framing. */
#include "bitstream.h"

#include <assert.h>
#include <stdio.h>

int main(void) {
    /* 1. Exp-Golomb unsigned + signed round-trip through EBSP emulation prevention. */
    uint8_t rbsp[64];
    asl_bs_writer w;
    asl_bs_init(&w, rbsp, sizeof(rbsp));
    asl_bs_write_bits(&w, 0x00, 8);
    asl_bs_write_bits(&w, 0x00, 8);
    asl_bs_write_bits(&w, 0x01, 8); /* forces emulation-prevention 0x03 byte */
    asl_bs_write_ue(&w, 0);
    asl_bs_write_ue(&w, 1);
    asl_bs_write_ue(&w, 42);
    asl_bs_write_ue(&w, 255);
    asl_bs_write_se(&w, -13);
    asl_bs_write_se(&w, 7);
    size_t rbsp_len = asl_bs_finish_rbsp(&w);
    assert(rbsp_len > 0);

    uint8_t nalu[128];
    uint8_t hdr = 0x67;
    size_t nalu_len = asl_emit_annexb_nalu(nalu, sizeof(nalu), &hdr, 1, rbsp, rbsp_len);
    assert(nalu_len > 8);
    assert(nalu[0] == 0 && nalu[1] == 0 && nalu[2] == 0 && nalu[3] == 1);
    assert(nalu[4] == 0x67);
    /* Verify 00 00 01 inside payload became 00 00 03 01. */
    assert(nalu[5] == 0x00 && nalu[6] == 0x00 && nalu[7] == 0x03 && nalu[8] == 0x01);

    /* Read back via asl_bs_reader and verify emulation prevention stripping + ue() values. */
    assert(asl_skip_start_code(nalu, nalu_len) == 4);
    asl_bs_reader r;
    asl_bsr_init(&r, nalu + 5, nalu_len - 5);
    assert(asl_bsr_read_bits(&r, 8) == 0x00);
    assert(asl_bsr_read_bits(&r, 8) == 0x00);
    assert(asl_bsr_read_bits(&r, 8) == 0x01);
    assert(asl_bsr_read_ue(&r) == 0);
    assert(asl_bsr_read_ue(&r) == 1);
    assert(asl_bsr_read_ue(&r) == 42);
    assert(asl_bsr_read_ue(&r) == 255);
    /* Signed -13 -> code 26, +7 -> code 13. */
    assert(asl_bsr_read_ue(&r) == 26);
    assert(asl_bsr_read_ue(&r) == 13);

    puts("vaapi bitstream_test PASSED");
    return 0;
}
