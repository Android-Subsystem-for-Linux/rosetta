/* Deterministic Exp-Golomb RBSP bit writer/reader with Annex-B EBSP framing. */
#ifndef ASL_VAAPI_BITSTREAM_H
#define ASL_VAAPI_BITSTREAM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    uint8_t *buf;
    size_t cap;
    size_t byte_pos;
    uint8_t bit_pos;
    bool overflow;
} asl_bs_writer;

static inline void asl_bs_init(asl_bs_writer *w, uint8_t *buf, size_t cap) {
    w->buf = buf;
    w->cap = cap;
    w->byte_pos = 0;
    w->bit_pos = 0;
    w->overflow = false;
    if (cap > 0) {
        buf[0] = 0;
    }
}

static inline void asl_bs_write_u1(asl_bs_writer *w, uint32_t bit) {
    if (w->overflow || w->byte_pos >= w->cap) {
        w->overflow = true;
        return;
    }
    if (bit & 1u) {
        w->buf[w->byte_pos] |= (uint8_t)(1u << (7u - w->bit_pos));
    }
    w->bit_pos++;
    if (w->bit_pos == 8) {
        w->bit_pos = 0;
        w->byte_pos++;
        if (w->byte_pos < w->cap) {
            w->buf[w->byte_pos] = 0;
        }
    }
}

static inline void asl_bs_write_bits(asl_bs_writer *w, uint32_t val, unsigned nbits) {
    for (unsigned i = nbits; i > 0; i--) {
        asl_bs_write_u1(w, (val >> (i - 1u)) & 1u);
    }
}

static inline void asl_bs_write_ue(asl_bs_writer *w, uint32_t val) {
    uint32_t code = val + 1u;
    unsigned bits = 0;
    for (uint32_t tmp = code; tmp > 0; tmp >>= 1u) {
        bits++;
    }
    unsigned leading_zeros = bits - 1u;
    for (unsigned i = 0; i < leading_zeros; i++) {
        asl_bs_write_u1(w, 0);
    }
    asl_bs_write_bits(w, code, bits);
}

static inline void asl_bs_write_se(asl_bs_writer *w, int32_t val) {
    uint32_t code = (val > 0) ? (uint32_t)(2 * val - 1) : (uint32_t)(-2 * val);
    asl_bs_write_ue(w, code);
}

static inline size_t asl_bs_finish_rbsp(asl_bs_writer *w) {
    asl_bs_write_u1(w, 1);
    while (w->bit_pos != 0 && !w->overflow) {
        asl_bs_write_u1(w, 0);
    }
    return w->overflow ? 0 : w->byte_pos;
}

/* Emits 00 00 00 01 + header_bytes + EBSP(rbsp) into out[0..out_cap]. */
static inline size_t asl_emit_annexb_nalu(
    uint8_t *out,
    size_t out_cap,
    const uint8_t *hdr,
    size_t hdr_len,
    const uint8_t *rbsp,
    size_t rbsp_len
) {
    size_t pos = 0;
    if (out_cap < 4 + hdr_len) {
        return 0;
    }
    out[pos++] = 0x00;
    out[pos++] = 0x00;
    out[pos++] = 0x00;
    out[pos++] = 0x01;
    memcpy(out + pos, hdr, hdr_len);
    pos += hdr_len;

    unsigned zeros = 0;
    for (size_t i = 0; i < rbsp_len; i++) {
        uint8_t b = rbsp[i];
        if (zeros >= 2 && b <= 0x03) {
            if (pos >= out_cap) {
                return 0;
            }
            out[pos++] = 0x03;
            zeros = 0;
        }
        if (pos >= out_cap) {
            return 0;
        }
        out[pos++] = b;
        zeros = (b == 0x00) ? (zeros + 1u) : 0u;
    }
    return pos;
}

typedef struct {
    const uint8_t *data;
    size_t len;
    size_t byte_pos;
    uint8_t bit_pos;
    unsigned zero_run;
    bool eof;
} asl_bs_reader;

static inline void asl_bsr_init(asl_bs_reader *r, const uint8_t *data, size_t len) {
    r->data = data;
    r->len = len;
    r->byte_pos = 0;
    r->bit_pos = 0;
    r->zero_run = 0;
    r->eof = (len == 0);
}

static inline uint32_t asl_bsr_read_u1(asl_bs_reader *r) {
    if (r->eof) {
        return 0;
    }
    if (r->bit_pos == 0) {
        /* Skip Annex-B emulation prevention byte 0x03 after 0x00 0x00. */
        if (r->zero_run >= 2 && r->byte_pos < r->len && r->data[r->byte_pos] == 0x03) {
            r->byte_pos++;
            r->zero_run = 0;
        }
        if (r->byte_pos >= r->len) {
            r->eof = true;
            return 0;
        }
    }
    uint8_t b = r->data[r->byte_pos];
    uint32_t bit = (uint32_t)((b >> (7u - r->bit_pos)) & 1u);
    r->bit_pos++;
    if (r->bit_pos == 8) {
        r->bit_pos = 0;
        r->byte_pos++;
        r->zero_run = (b == 0x00) ? (r->zero_run + 1u) : 0u;
        if (r->byte_pos >= r->len) {
            r->eof = true;
        }
    }
    return bit;
}

static inline uint32_t asl_bsr_read_bits(asl_bs_reader *r, unsigned nbits) {
    uint32_t val = 0;
    for (unsigned i = 0; i < nbits; i++) {
        val = (val << 1u) | asl_bsr_read_u1(r);
    }
    return val;
}

static inline uint32_t asl_bsr_read_ue(asl_bs_reader *r) {
    unsigned zeros = 0;
    while (!r->eof && asl_bsr_read_u1(r) == 0 && zeros < 31) {
        zeros++;
    }
    if (zeros == 0) {
        return 0;
    }
    return ((1u << zeros) - 1u) + asl_bsr_read_bits(r, zeros);
}

/* Returns byte offset past an optional Annex-B start code (00 00 01 or 00 00 00 01). */
static inline size_t asl_skip_start_code(const uint8_t *p, size_t len) {
    if (len >= 4 && p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == 1) {
        return 4;
    }
    if (len >= 3 && p[0] == 0 && p[1] == 0 && p[2] == 1) {
        return 3;
    }
    return 0;
}

#endif /* ASL_VAAPI_BITSTREAM_H */
