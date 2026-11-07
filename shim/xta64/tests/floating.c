#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "floating.h"

static void equal(uint64_t actual, uint64_t expected, const char* field)
{
    if(actual != expected) {
        fprintf(stderr, "%s: actual=%016llx expected=%016llx\n", field,
                (unsigned long long)actual, (unsigned long long)expected);
        exit(1);
    }
}

struct Encoding { const char* name; uint64_t binary64, significand; uint16_t exponent; };

static void roundtrip_encodings(void)
{
    const struct Encoding cases[] = {
        {"zero", 0, 0, 0}, {"negative-zero", 0x8000000000000000, 0, 0x8000},
        {"one", 0x3ff0000000000000, 0x8000000000000000, 0x3fff},
        {"one-and-half", 0x3ff8000000000000, 0xc000000000000000, 0x3fff},
        {"negative-two-and-half", 0xc004000000000000, 0xa000000000000000, 0xc000},
        {"infinity", 0x7ff0000000000000, 0x8000000000000000, 0x7fff},
        {"negative-infinity", 0xfff0000000000000, 0x8000000000000000, 0xffff},
        {"quiet-nan", 0x7ff8000000000000, 0xc000000000000000, 0x7fff},
        {"smallest-normal", 0x0010000000000000, 0x8000000000000000, 0x3c01},
        {"smallest-subnormal", 1, 0x8000000000000000, 0x3bcd},
        {"largest-subnormal", 0x000fffffffffffff, 0xfffffffffffff000, 0x3c00},
        {"largest-finite", 0x7fefffffffffffff, 0xfffffffffffff800, 0x43fe},
    };
    x64emu_t* emu = calloc(1, sizeof(*emu));
    if(!emu) exit(1);
    for(size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        memset(emu, 0, sizeof(*emu));
        emu->cw.x16 = 0x037f;
        emu->mxcsr.x32 = 0x1f80;
        emu->x87[0].q = cases[i].binary64;
        ExecutionFloatingPoint floating = {0};
        xta64_floating_import(emu, &floating);
        uint64_t significand;
        uint16_t exponent;
        memcpy(&significand, floating.values[0], sizeof(significand));
        memcpy(&exponent, floating.values[0] + 8, sizeof(exponent));
        equal(significand, cases[i].significand, cases[i].name);
        equal(exponent, cases[i].exponent, cases[i].name);
        xta64_floating_export(emu, &floating);
        equal(emu->x87[0].q, cases[i].binary64, cases[i].name);
    }
    free(emu);
}

static void rounding_and_cached_extended(void)
{
    const struct Encoding cases[] = {
        {"tie-even-down", 0x3ff0000000000000, 0x8000000000000400, 0x3fff},
        {"tie-even-up", 0x3ff0000000000002, 0x8000000000000c00, 0x3fff},
        {"round-carry", 0x4000000000000000, 0xfffffffffffffc00, 0x3fff},
        {"underflow-tie", 0, 0x8000000000000000, 0x3bcc},
        {"underflow-above-tie", 1, 0x8000000000000001, 0x3bcc},
        {"overflow", 0x7ff0000000000000, 0x8000000000000000, 0x43ff},
        {"nan-payload", 0x7ff0000000000001, 0x8000000000000001, 0x7fff},
    };
    x64emu_t* emu = calloc(1, sizeof(*emu));
    if(!emu) exit(1);
    for(size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        ExecutionFloatingPoint floating = {.status = 0x037f, .mxcsr = 0x1f80};
        memcpy(floating.values[0], &cases[i].significand, 8);
        memcpy(floating.values[0] + 8, &cases[i].exponent, 2);
        xta64_floating_export(emu, &floating);
        equal(emu->x87[0].q, cases[i].binary64, cases[i].name);
        if(cases[i].binary64 != 0) {
            ExecutionFloatingPoint restored = {0};
            xta64_floating_import(emu, &restored);
            if(memcmp(restored.values[0], floating.values[0], 10)) {
                fprintf(stderr, "%s: cached 80-bit value lost\n", cases[i].name);
                exit(1);
            }
        }
    }
    free(emu);
}

static void mmx_and_control(void)
{
    x64emu_t* emu = calloc(1, sizeof(*emu));
    if(!emu) exit(1);
    emu->fpu_tags = 0xffff;
    emu->top = 5;
    emu->cw.x16 = 0x027f;
    emu->sw.x16 = 0x0041;
    emu->mxcsr.x32 = 0x5f80;
    for(unsigned i = 0; i < 8; ++i) emu->mmx[i].q = 0x1122334455667700ULL + i;
    ExecutionFloatingPoint floating = {0};
    xta64_floating_import(emu, &floating);
    equal(floating.status, 0xffff00000000ULL | ((uint64_t)(0x0041 | (5 << 11)) << 16) | 0x027f, "control words");
    equal(floating.mxcsr, 0x5f80, "MXCSR");
    for(unsigned i = 0; i < 8; ++i) {
        uint64_t value;
        memcpy(&value, floating.values[i], 8);
        equal(value, emu->mmx[i].q, "MMX import");
        floating.values[i][0] ^= 0x80;
    }
    xta64_floating_export(emu, &floating);
    equal(emu->fpu_stack, 0, "empty stack depth");
    equal(emu->top, 5, "TOP");
    for(unsigned i = 0; i < 8; ++i) equal(emu->mmx[i].q, (0x1122334455667700ULL + i) ^ 0x80, "MMX export");
    free(emu);
}

int main(void)
{
    roundtrip_encodings();
    rounding_and_cached_extended();
    mmx_and_control();
    puts("xta64 floating-point conversion: encodings, rounding, 80-bit cache and MMX passed");
    return 0;
}
