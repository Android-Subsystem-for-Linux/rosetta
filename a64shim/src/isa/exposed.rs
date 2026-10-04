//! 目标 HWCAP 指令的 NDK Clang 编码核对输入。
#![forbid(unsafe_code)]

pub const OPS: &[(u32, &str, u64)] = &[
    (0x4e284820, "aese", 0x8),             // aese v0.16b,v1.16b
    (0x4e285820, "aesd", 0x8),             // aesd v0.16b,v1.16b
    (0x4e286820, "aesmc", 0x8),            // aesmc v0.16b,v1.16b
    (0x4e287820, "aesimc", 0x8),           // aesimc v0.16b,v1.16b
    (0x0ee2e020, "pmull", 0x10),           // pmull v0.1q,v1.1d,v2.1d
    (0x4ee2e020, "pmull2", 0x10),          // pmull2 v0.1q,v1.2d,v2.2d
    (0x5e020020, "sha1c", 0x20),           // sha1c q0,s1,v2.4s
    (0x5e280820, "sha1h", 0x20),           // sha1h s0,s1
    (0x5e023020, "sha1su0", 0x20),         // sha1su0 v0.4s,v1.4s,v2.4s
    (0x5e024020, "sha256h", 0x40),         // sha256h q0,q1,v2.4s
    (0x5e026020, "sha256su1", 0x40),       // sha256su1 v0.4s,v1.4s,v2.4s
    (0x9ac24c20, "crc32x", 0x80),          // crc32x w0,w1,x2
    (0x9ac25c20, "crc32cx", 0x80),         // crc32cx w0,w1,x2
    (0x1ee22820, "fadd_h", 0x200),         // fadd h0,h1,h2
    (0x1e23c020, "fcvt_h", 0x200),         // fcvt h0,s1
    (0x4e421420, "fadd_v8h", 0x400),       // fadd v0.8h,v1.8h,v2.8h
    (0x6e828420, "sqrdmlah", 0x1000),      // sqrdmlah v0.4s,v1.4s,v2.4s
    (0x6e828c20, "sqrdmlsh", 0x1000),      // sqrdmlsh v0.4s,v1.4s,v2.4s
    (0x1e7e0020, "fjcvtzs", 0x2000),       // fjcvtzs w0,d1
    (0x6e82cc20, "fcmla", 0x4000),         // fcmla v0.4s,v1.4s,v2.4s,#90
    (0x6e82e420, "fcadd", 0x4000),         // fcadd v0.4s,v1.4s,v2.4s,#90
    (0xce020c20, "eor3", 0x20000),         // eor3 v0.16b,v1.16b,v2.16b,v3.16b
    (0xce220c20, "bcax", 0x20000),         // bcax v0.16b,v1.16b,v2.16b,v3.16b
    (0xce628c20, "rax1", 0x20000),         // rax1 v0.2d,v1.2d,v2.2d
    (0xce821c20, "xar", 0x20000),          // xar v0.2d,v1.2d,v2.2d,#7
    (0xce420c20, "sm3ss1", 0x40000),       // sm3ss1 v0.4s,v1.4s,v2.4s,v3.4s
    (0xce429020, "sm3tt1a", 0x40000),      // sm3tt1a v0.4s,v1.4s,v2.s[1]
    (0xcec08420, "sm4e", 0x80000),         // sm4e v0.4s,v1.4s
    (0xce62c820, "sm4ekey", 0x80000),      // sm4ekey v0.4s,v1.4s,v2.4s
    (0x4e829420, "sdot", 0x100000),        // sdot v0.4s,v1.16b,v2.16b
    (0x6e829420, "udot", 0x100000),        // udot v0.4s,v1.16b,v2.16b
    (0xce628020, "sha512h", 0x200000),     // sha512h q0,q1,v2.2d
    (0xce628820, "sha512su1", 0x200000),   // sha512su1 v0.2d,v1.2d,v2.2d
    (0x4e22ec20, "fmlal", 0x800000),       // fmlal v0.4s,v1.4h,v2.4h
    (0x6e22cc20, "fmlal2", 0x800000),      // fmlal2 v0.4s,v1.4h,v2.4h
    (0x0e22ec20, "fmlal_2s", 0x800000),
    (0x2e22cc20, "fmlal2_2s", 0x800000),
    (0x0ea2ec20, "fmlsl_2s", 0x800000),
    (0x4ea2ec20, "fmlsl_4s", 0x800000),
    (0x2ea2cc20, "fmlsl2_2s", 0x800000),
    (0x6ea2cc20, "fmlsl2_4s", 0x800000),
    // 高编号 Q 与 lane 0/7：NDK Clang fp16fml-oracle.s 独立核对。
    (0x0f8f039f, "fmlal_2s_lane0", 0x800000),
    (0x0fbf0b9f, "fmlal_2s_lane7", 0x800000),
    (0x4f8f039f, "fmlal_4s_lane0", 0x800000),
    (0x4fbf0b9f, "fmlal_4s_lane7", 0x800000),
    (0x2f8f839f, "fmlal2_2s_lane0", 0x800000),
    (0x2fbf8b9f, "fmlal2_2s_lane7", 0x800000),
    (0x6f8f839f, "fmlal2_4s_lane0", 0x800000),
    (0x6fbf8b9f, "fmlal2_4s_lane7", 0x800000),
    (0x0f8f439f, "fmlsl_2s_lane0", 0x800000),
    (0x0fbf4b9f, "fmlsl_2s_lane7", 0x800000),
    (0x4f8f439f, "fmlsl_4s_lane0", 0x800000),
    (0x4fbf4b9f, "fmlsl_4s_lane7", 0x800000),
    (0x2f8fc39f, "fmlsl2_2s_lane0", 0x800000),
    (0x2fbfcb9f, "fmlsl2_2s_lane7", 0x800000),
    (0x6f8fc39f, "fmlsl2_4s_lane0", 0x800000),
    (0x6fbfcb9f, "fmlsl2_4s_lane7", 0x800000),
    (0xd500401f, "cfinv", 0x8000000),      // cfinv
    (0xba00860f, "rmif_x16", 0x8000000),   // rmif x16,#1,#15
    (0x3a000a2d, "setf8_w17", 0x8000000),  // setf8 w17
    (0x3a004b8d, "setf16_w28", 0x8000000), // setf16 w28
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        abi::GuestPc,
        arena::table::Geometry,
        isa::{self, Action},
        translate::{EntryContract, block},
    };
    #[test]
    fn exposed_cpu_operations_are_classified_and_emitted() {
        for (word, name, _) in OPS {
            assert!(
                !matches!(isa::decode(*word, 0x10000).action, Action::Reject(_)),
                "{name} 被拒绝"
            );
            block::compile(
                GuestPc(0x10000),
                &[*word, 0xd4000001],
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
            )
            .unwrap_or_else(|e| panic!("{name} 发射失败: {e}"));
        }
    }
}
