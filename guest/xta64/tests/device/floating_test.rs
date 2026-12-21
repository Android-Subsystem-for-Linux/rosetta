//! 设备上的 x87/MMX 转换探针：核对编码、就近偶数舍入、80 位缓存与 MMX。
//! 由 `bazel run //tools/device -- floating` 构建并在 Hosted rootfs 中运行。

use asl_abi_shim::ExecutionFloatingPoint;
use std::process::exit;
use xta64::ffi::box64::x64emu_s;
use xta64::floating::{export, import};

fn equal(actual: u64, expected: u64, field: &str) {
    if actual != expected {
        eprintln!("{field}: actual={actual:016x} expected={expected:016x}");
        exit(1);
    }
}

fn new_emu() -> Box<x64emu_s> {
    // SAFETY: x64emu_s 的全部字段都是整数、指针或联合体，零值合法。
    Box::new(unsafe { core::mem::zeroed() })
}

fn empty_floating() -> ExecutionFloatingPoint {
    // SAFETY: 同上；公开状态是纯 POD。
    unsafe { core::mem::zeroed() }
}

struct Encoding {
    name: &'static str,
    binary64: u64,
    significand: u64,
    exponent: u16,
}

const ROUNDTRIP: [Encoding; 12] = [
    Encoding {
        name: "zero",
        binary64: 0,
        significand: 0,
        exponent: 0,
    },
    Encoding {
        name: "negative-zero",
        binary64: 0x8000_0000_0000_0000,
        significand: 0,
        exponent: 0x8000,
    },
    Encoding {
        name: "one",
        binary64: 0x3ff0_0000_0000_0000,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x3fff,
    },
    Encoding {
        name: "one-and-half",
        binary64: 0x3ff8_0000_0000_0000,
        significand: 0xc000_0000_0000_0000,
        exponent: 0x3fff,
    },
    Encoding {
        name: "negative-two-and-half",
        binary64: 0xc004_0000_0000_0000,
        significand: 0xa000_0000_0000_0000,
        exponent: 0xc000,
    },
    Encoding {
        name: "infinity",
        binary64: 0x7ff0_0000_0000_0000,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x7fff,
    },
    Encoding {
        name: "negative-infinity",
        binary64: 0xfff0_0000_0000_0000,
        significand: 0x8000_0000_0000_0000,
        exponent: 0xffff,
    },
    Encoding {
        name: "quiet-nan",
        binary64: 0x7ff8_0000_0000_0000,
        significand: 0xc000_0000_0000_0000,
        exponent: 0x7fff,
    },
    Encoding {
        name: "smallest-normal",
        binary64: 0x0010_0000_0000_0000,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x3c01,
    },
    Encoding {
        name: "smallest-subnormal",
        binary64: 1,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x3bcd,
    },
    Encoding {
        name: "largest-subnormal",
        binary64: 0x000f_ffff_ffff_ffff,
        significand: 0xffff_ffff_ffff_f000,
        exponent: 0x3c00,
    },
    Encoding {
        name: "largest-finite",
        binary64: 0x7fef_ffff_ffff_ffff,
        significand: 0xffff_ffff_ffff_f800,
        exponent: 0x43fe,
    },
];

const ROUNDING: [Encoding; 7] = [
    Encoding {
        name: "tie-even-down",
        binary64: 0x3ff0_0000_0000_0000,
        significand: 0x8000_0000_0000_0400,
        exponent: 0x3fff,
    },
    Encoding {
        name: "tie-even-up",
        binary64: 0x3ff0_0000_0000_0002,
        significand: 0x8000_0000_0000_0c00,
        exponent: 0x3fff,
    },
    Encoding {
        name: "round-carry",
        binary64: 0x4000_0000_0000_0000,
        significand: 0xffff_ffff_ffff_fc00,
        exponent: 0x3fff,
    },
    Encoding {
        name: "underflow-tie",
        binary64: 0,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x3bcc,
    },
    Encoding {
        name: "underflow-above-tie",
        binary64: 1,
        significand: 0x8000_0000_0000_0001,
        exponent: 0x3bcc,
    },
    Encoding {
        name: "overflow",
        binary64: 0x7ff0_0000_0000_0000,
        significand: 0x8000_0000_0000_0000,
        exponent: 0x43ff,
    },
    Encoding {
        name: "nan-payload",
        binary64: 0x7ff0_0000_0000_0001,
        significand: 0x8000_0000_0000_0001,
        exponent: 0x7fff,
    },
];

fn roundtrip_encodings() {
    let mut emu = new_emu();
    let base: *mut x64emu_s = &mut *emu;
    // SAFETY: emu 是本节独占的有效 x64emu_t。
    unsafe {
        for case in &ROUNDTRIP {
            // 每个用例从全零的 x64emu_t 开始，仅槽 0 有效（TOP=0, fpu_stack=1, fpu_tags=0xfffc）。
            *base = core::mem::zeroed();
            (*base).cw.x16 = 0x037f;
            (*base).fpu_stack = 1;
            (*base).fpu_tags = 0xfffc;
            (*base).mxcsr.x32 = 0x1f80;
            (*base).x87[0].q = case.binary64;
            let mut floating = empty_floating();
            let mut zero = true;
            let x87_zero = import(base, &mut floating, &mut zero);
            assert!(!x87_zero);
            equal(
                u64::from_ne_bytes(floating.values[0][..8].try_into().unwrap()),
                case.significand,
                case.name,
            );
            equal(
                u16::from_ne_bytes(floating.values[0][8..10].try_into().unwrap()) as u64,
                case.exponent as u64,
                case.name,
            );
            export(base, &floating, x87_zero, Some(&mut zero));
            equal((*base).x87[0].q, case.binary64, case.name);
        }
    }
}

fn rounding_and_cached_extended() {
    let mut emu = new_emu();
    let base: *mut x64emu_s = &mut *emu;
    // SAFETY: emu 是本节独占的有效 x64emu_t。
    unsafe {
        for case in &ROUNDING {
            let mut floating = empty_floating();
            floating.status = 0x037f | (0xfffc_u64 << 32);
            floating.mxcsr = 0x1f80;
            floating.values[0][..8].copy_from_slice(&case.significand.to_ne_bytes());
            floating.values[0][8..10].copy_from_slice(&case.exponent.to_ne_bytes());
            export(base, &floating, false, None);
            equal((*base).x87[0].q, case.binary64, case.name);
            if case.binary64 != 0 {
                let mut restored = empty_floating();
                let mut zero = true;
                assert!(!import(base, &mut restored, &mut zero));
                if restored.values[0][..10] != floating.values[0][..10] {
                    eprintln!("{}: cached 80-bit value lost", case.name);
                    exit(1);
                }
            }
        }
    }
}

fn mmx_and_control() {
    let mut emu = new_emu();
    let base: *mut x64emu_s = &mut *emu;
    // SAFETY: emu 是本节独占的有效 x64emu_t。
    unsafe {
        (*base).fpu_tags = 0xffff;
        (*base).top = 5;
        (*base).cw.x16 = 0x027f;
        (*base).sw.x16 = 0x0041;
        (*base).mxcsr.x32 = 0x5f80;
        for index in 0..8 {
            (*base).mmx[index].q = 0x1122_3344_5566_7700 + index as u64;
        }
        let mut floating = empty_floating();
        let mut zero = true;
        // FTW == 0xffff 但 MMX 非零时绝不可跳过。
        assert!(!import(base, &mut floating, &mut zero));
        assert!(!zero);
        equal(
            floating.status,
            0xffff_0000_0000 | (((0x0041 | (5 << 11)) as u64) << 16) | 0x027f,
            "control words",
        );
        equal(floating.mxcsr as u64, 0x5f80, "MXCSR");
        for (index, value) in floating.values[..8].iter_mut().enumerate() {
            equal(
                u64::from_ne_bytes(value[..8].try_into().unwrap()),
                (*base).mmx[index].q,
                "MMX import",
            );
            value[0] ^= 0x80;
        }
        export(base, &floating, false, Some(&mut zero));
        equal((*base).fpu_stack as u64, 0, "empty stack depth");
        equal((*base).top as u64, 5, "TOP");
        for index in 0..8 {
            equal(
                (*base).mmx[index].q,
                (0x1122_3344_5566_7700 + index as u64) ^ 0x80,
                "MMX export",
            );
        }

        // 清零全部 MMX 后再次复用同一 floating：须将先前非零 values 清零并返回 true。
        for index in 0..8 {
            (*base).mmx[index].q = 0;
        }
        assert!(import(base, &mut floating, &mut zero));
        assert!(zero);
        assert_eq!(floating.values, [[0; 16]; 8]);
        // 首次 export 清理 fpu_ld 哨兵，第二次在 fpu_ld 干净时直接跳过。
        (*base).fpu_ld[0].uref = 0x1234;
        xta64::floating::mark_fpu_ld_dirty();
        export(base, &floating, true, Some(&mut zero));
        equal((*base).fpu_ld[0].uref, 0, "dirty fpu_ld cleared");
        assert!(zero);
    }
}

fn nonzero_top_and_mmx_active_mode() {
    let mut emu = new_emu();
    let base: *mut x64emu_s = &mut *emu;
    // SAFETY: emu 是本节独占的有效 x64emu_t。
    unsafe {
        // 非零 TOP=6：逻辑 ST(0)=R[6]=1.5、ST(1)=R[7]=2.5，Box64 逻辑 tags = 0xfff0。
        *base = core::mem::zeroed();
        (*base).cw.x16 = 0x037f;
        (*base).top = 6;
        (*base).fpu_stack = 2;
        (*base).fpu_tags = 0xfff0;
        (*base).x87[6].q = 1.5_f64.to_bits();
        (*base).x87[7].q = 2.5_f64.to_bits();
        let mut floating = empty_floating();
        let mut zero = true;
        assert!(!import(base, &mut floating, &mut zero));
        // 物理 FTW：R[6] 与 R[7] 非空（00），R[0..5] 为空（11）-> 0x0fff。
        equal((floating.status >> 32) & 0xffff, 0x0fff, "physical FTW");
        equal((floating.status >> 27) & 7, 6, "TOP");
        equal(
            u64::from_ne_bytes(floating.values[6][..8].try_into().unwrap()),
            0xc000_0000_0000_0000,
            "R[6] sig",
        );
        equal(
            u16::from_ne_bytes(floating.values[6][8..10].try_into().unwrap()) as u64,
            0x3fff,
            "R[6] exp",
        );
        equal(
            u64::from_ne_bytes(floating.values[7][..8].try_into().unwrap()),
            0xa000_0000_0000_0000,
            "R[7] sig",
        );
        equal(
            u16::from_ne_bytes(floating.values[7][8..10].try_into().unwrap()) as u64,
            0x4000,
            "R[7] exp",
        );
        *base = core::mem::zeroed();
        export(base, &floating, false, Some(&mut zero));
        equal((*base).top as u64, 6, "exported TOP");
        equal((*base).fpu_stack as u64, 2, "exported fpu_stack");
        equal((*base).fpu_tags, 0xfff0, "exported logical fpu_tags");
        equal((*base).x87[6].q, 1.5_f64.to_bits(), "exported R[6]");
        equal((*base).x87[7].q, 2.5_f64.to_bits(), "exported R[7]");

        // MMX 模式（TOP=0, FTW=0, 写入槽 bytes 8..10 == 0xffff）：导出必须填入 emu.mmx 且保持 fpu_stack == 0。
        let mut mmx_floating = empty_floating();
        mmx_floating.status = 0x037f;
        mmx_floating.mxcsr = 0x1f80;
        for index in 0..8 {
            let val = 0xdead_beef_cafe_0000_u64 + index as u64;
            mmx_floating.values[index][..8].copy_from_slice(&val.to_ne_bytes());
            mmx_floating.values[index][8..10].copy_from_slice(&0xffff_u16.to_ne_bytes());
        }
        *base = core::mem::zeroed();
        export(base, &mmx_floating, false, Some(&mut zero));
        equal((*base).top as u64, 0, "MMX TOP");
        equal((*base).fpu_stack as u64, 0, "MMX fpu_stack");
        equal((*base).fpu_tags, 0, "MMX fpu_tags");
        for index in 0..8 {
            let expected = 0xdead_beef_cafe_0000_u64 + index as u64;
            equal((*base).mmx[index].q, expected, "MMX export value");
            (*base).mmx[index].q = expected ^ 0xff;
        }
        let mut reimported = empty_floating();
        assert!(!import(base, &mut reimported, &mut zero));
        equal((reimported.status >> 32) & 0xffff, 0, "MMX reimport FTW");
        for index in 0..8 {
            let expected = (0xdead_beef_cafe_0000_u64 + index as u64) ^ 0xff;
            equal(
                u64::from_ne_bytes(reimported.values[index][..8].try_into().unwrap()),
                expected,
                "MMX reimport low",
            );
            equal(
                u16::from_ne_bytes(reimported.values[index][8..10].try_into().unwrap()) as u64,
                0xffff,
                "MMX reimport upper",
            );
        }
    }
}

fn main() {
    roundtrip_encodings();
    rounding_and_cached_extended();
    mmx_and_control();
    nonzero_top_and_mmx_active_mode();
    println!("xta64 floating-point conversion: encodings, rounding, 80-bit cache and MMX passed");
}
