// x87 栈非空时的寄存器转换（栈为空的常见情形在 floating.h 中内联完成）。Box64 把 x87
// 寄存器按物理槽存成 double，fpu_ld 缓存最近一次的 80 位原值；公开状态按 ST(i) 保存
// 80 位值。转换只用整数运算：xta64 运行在 guest 的 A64 FPCR 下，不能受其舍入模式影响，
// 也不能改写 FPSR 的累积标志。
#include <string.h>
#include "floating.h"

static void double_to_extended(uint64_t bits, uint8_t extended[10])
{
    uint16_t sign = (uint16_t)((bits >> 63) << 15);
    unsigned exponent = (bits >> 52) & 0x7ff;
    uint64_t fraction = bits & 0x000fffffffffffffULL;
    uint16_t biased;
    uint64_t significand;
    if (exponent == 0x7ff) {
        biased = 0x7fff;
        significand = 0x8000000000000000ULL | (fraction << 11);
    } else if (exponent == 0) {
        if (fraction == 0) {
            biased = 0;
            significand = 0;
        } else {
            int highest = 63 - __builtin_clzll(fraction);
            biased = (uint16_t)(highest - 1074 + 16383);
            significand = fraction << (63 - highest);
        }
    } else {
        biased = (uint16_t)(exponent - 1023 + 16383);
        significand = 0x8000000000000000ULL | (fraction << 11);
    }
    biased |= sign;
    memcpy(extended, &significand, 8);
    memcpy(extended + 8, &biased, 2);
}

// 截去的低位按就近偶数舍入；进位溢出到上一位时自然进入下一个指数。
static uint64_t round_shifted(uint64_t value, unsigned shift)
{
    if (shift == 0)
        return value;
    if (shift > 64)
        return 0;
    uint64_t result = shift == 64 ? 0 : value >> shift;
    uint64_t rest = shift == 64 ? value : value & ((1ULL << shift) - 1);
    uint64_t half = 1ULL << (shift - 1);
    if (rest > half || (rest == half && (result & 1)))
        ++result;
    return result;
}

static uint64_t extended_to_double(const uint8_t extended[10])
{
    uint64_t significand;
    uint16_t sign_exponent;
    memcpy(&significand, extended, 8);
    memcpy(&sign_exponent, extended + 8, 2);
    uint64_t sign = (uint64_t)(sign_exponent & 0x8000) << 48;
    int exponent = sign_exponent & 0x7fff;
    if (exponent == 0x7fff) {
        uint64_t fraction = significand & 0x7fffffffffffffffULL;
        uint64_t payload = fraction >> 11;
        // 只在低位有载荷的 NaN 仍须是 NaN。
        if (fraction != 0 && payload == 0)
            payload = 1;
        return sign | 0x7ff0000000000000ULL | payload;
    }
    if (significand == 0)
        return sign;
    // 值为 significand × 2^(exponent - 16383 - 63)；伪非规格数的指数按 1 计。
    int normalized = exponent ? exponent : 1;
    int leading = __builtin_clzll(significand);
    significand <<= leading;
    int biased = normalized - leading - 16383 + 1023;
    if (biased >= 0x7ff)
        return sign | 0x7ff0000000000000ULL;
    if (biased > 0)
        return sign | (((uint64_t)(biased - 1) << 52) + round_shifted(significand, 11));
    return sign | round_shifted(significand, (unsigned)(12 - biased));
}

void xta64_floating_import_stack(const x64emu_t* emu, ExecutionFloatingPoint* floating)
{
    unsigned top = emu->top & 7;
    unsigned stack = 8 - top;
    for (unsigned index = 0; index < 8; ++index) {
        uint8_t* value = floating->values[index];
        memset(value, 0, 16);
        if (index >= stack) {
            memcpy(value, &emu->mmx[index].q, 8);
            continue;
        }
        unsigned physical = (top + index) & 7;
        const fpu_ld_t* cached = &emu->fpu_ld[physical];
        if (cached->uref != 0 && cached->uref == emu->x87[physical].q) {
            memcpy(value, &cached->ld.l.lower, 8);
            memcpy(value + 8, &cached->ld.l.upper, 2);
        } else {
            double_to_extended(emu->x87[physical].q, value);
        }
    }
}

void xta64_floating_export_stack(x64emu_t* emu, const ExecutionFloatingPoint* floating)
{
    unsigned top = (floating->status >> 27) & 7;
    uint16_t tags = (uint16_t)(floating->status >> 32);
    int used = 0;
    for (unsigned index = 0; index < 8; ++index)
        used += ((tags >> (index * 2)) & 3) != 3;
    emu->fpu_stack = used;
    unsigned stack = 8 - top;
    for (unsigned index = 0; index < 8; ++index) {
        const uint8_t* value = floating->values[index];
        if (index >= stack) {
            memcpy(&emu->mmx[index].q, value, 8);
            emu->fpu_ld[index].uref = 0;
            continue;
        }
        unsigned physical = (top + index) & 7;
        fpu_ld_t* cached = &emu->fpu_ld[physical];
        uint64_t binary64 = extended_to_double(value);
        emu->x87[physical].q = binary64;
        memcpy(&cached->ld.l.lower, value, 8);
        memcpy(&cached->ld.l.upper, value + 8, 2);
        cached->uref = binary64;
    }
}
