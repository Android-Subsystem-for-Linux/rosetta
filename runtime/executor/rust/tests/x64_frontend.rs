//! x64 与 x87 前端译码、标志活跃性、区域与原子发射集成测试。

#[path = "support/atomic.rs"]
mod atomic_emission;

mod x64_frontend {
    mod atomic;
    mod avx;
    mod bit_test;
    mod bitcount;
    mod bmi;
    mod byteswap;
    mod carry;
    mod cmpxchg16b;
    mod cmpxchg8b;
    mod compare_string;
    mod conditions;
    mod control;
    mod crc32;
    mod crypto;
    mod direction;
    mod divide;
    mod double_shift;
    mod extract;
    mod flags;
    mod flags_liveness;
    mod hash;
    mod jump;
    mod locked_binary;
    mod locked_carry;
    mod locked_unary;
    mod memory_binary;
    mod mmx;
    mod multiply;
    mod mulx;
    mod operands;
    mod ordering;
    mod permute;
    mod regions;
    mod rotate;
    mod shifts;
    mod shiftx;
    mod sign_extension;
    mod simd;
    mod simd_lanes;
    mod simd_shifts;
    mod stack_decode;
    mod string;
    mod string_compare;
    mod unary;
    mod v3_isa;
    mod x86;
    mod x87_stack;
    mod xchg;
    mod xsave;
}
