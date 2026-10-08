//! NDK Clang 编码核对集。执行差分另由设备探针验证。
#![forbid(unsafe_code)]

use super::*;
use crate::{
    abi::GuestPc,
    arena::table::Geometry,
    translate::{EntryContract, block},
};

#[test]
fn msr_uses_all_five_register_bits_for_touches_and_renaming() {
    for base in [0xd51b_d040, 0xd51b_4200, 0xd51b_4400] {
        for index in 0..32u8 {
            let word = base | u32::from(index);
            let decoded = decode(word, 0x10000);
            assert_eq!(
                decoded.touches.bits(),
                if index == 31 { 0 } else { 1u32 << index }
            );
            if index < 31 {
                let mut map = rename::identity();
                let destination = (index + 7) % 31;
                map[index as usize] = Reg::new(destination).unwrap();
                assert_eq!(
                    rename::rename(word, &map).unwrap(),
                    base | u32::from(destination)
                );
            }
        }
    }
    // PSTATE immediate 使用 CRm 而非 Rt，不能受到修正规则影响。
    assert_eq!(decode(0xd503_415f, 0x10000).touches.bits(), 0);
}

#[test]
fn fp16_fml_high_vector_operands_and_lane_seven_are_preserved() {
    let word = 0x6fbfcb9f; // clang: fmlsl2 v31.4s,v28.4h,v15.h[7]
    let instruction = decode(word, 0x10000);
    assert_eq!(instruction.action, Action::Verbatim);
    assert_eq!(instruction.touches.bits(), 0);
    assert!(instruction.vector);
    let raw = instruction.instruction.unwrap();
    assert_eq!(raw.opcode, Opcode::FMLSL2);
    assert!(matches!(
        raw.operands[0],
        Operand::SIMDRegisterElements(_, 31, _)
    ));
    assert!(matches!(
        raw.operands[1],
        Operand::SIMDRegisterElements(_, 28, _)
    ));
    assert!(matches!(
        raw.operands[2],
        Operand::SIMDRegisterElementsLane(_, 15, _, 7)
    ));
    let mut map = rename::identity();
    map[28] = Reg::X16;
    assert_eq!(rename::rename(word, &map).unwrap(), word);
}

#[test]
fn exposed_address_shapes_are_decoded_and_compiled() {
    let cases: &[(u32, &str)] = &[
        (0xf9400c20, "ldr\tx0, [x1, #0x18]"),
        (0xb9000c20, "str\tw0, [x1, #0xc]"),
        (0x39800420, "ldrsb\tx0, [x1, #0x1]"),
        (0x79c00420, "ldrsh\tw0, [x1, #0x2]"),
        (0xb9800420, "ldrsw\tx0, [x1, #0x4]"),
        (0x3dc00820, "ldr\tq0, [x1, #0x20]"),
        (0xfd000420, "str\td0, [x1, #0x8]"),
        (0xf8627820, "ldr\tx0, [x1, x2, lsl #3]"),
        (0xb822d820, "str\tw0, [x1, w2, sxtw #2]"),
        (0x3ce27820, "ldr\tq0, [x1, x2, lsl #4]"),
        (0xf85f8020, "ldur\tx0, [x1, #-0x8]"),
        (0x3c9f0020, "stur\tq0, [x1, #-0x10]"),
        (0xf8408c20, "ldr\tx0, [x1, #0x8]!"),
        (0x3c810420, "str\tq0, [x1], #0x10"),
        (0xa9410820, "ldp\tx0, x2, [x1, #0x10]"),
        (0xadbf07e0, "stp\tq0, q1, [sp, #-0x20]!"),
        (0x6cc10420, "ldp\td0, d1, [x1], #0x10"),
        (0x69410820, "ldpsw\tx0, x2, [x1, #0x8]"),
        (0xa8410820, "ldnp\tx0, x2, [x1, #0x10]"),
        (0xac010420, "stnp\tq0, q1, [x1, #0x20]"),
        (0x4cdfa020, "ld1\t{ v0.16b, v1.16b }, [x1], #32"),
        (0x4c828820, "st2\t{ v0.4s, v1.4s }, [x1], x2"),
        (0x4c404420, "ld3\t{ v0.8h, v1.8h, v2.8h }, [x1]"),
        (0x0dbf2820, "st4\t{ v0.b, v1.b, v2.b, v3.b }[2], [x1], #4"),
        (0x4ddfc820, "ld1r\t{ v0.4s }, [x1], #4"),
        (0xc8dffc20, "ldar\tx0, [x1]"),
        (0x889ffc20, "stlr\tw0, [x1]"),
        (0xf8bfc020, "ldapr\tx0, [x1]"),
        (0xd95f8020, "ldapur\tx0, [x1, #-0x8]"),
        (0xd9008020, "stlur\tx0, [x1, #0x8]"),
        (0xc85f7c20, "ldxr\tx0, [x1]"),
        (0xc8027c20, "stxr\tw2, x0, [x1]"),
        (0xc87f8820, "ldaxp\tx0, x2, [x1]"),
        (0xc8238820, "stlxp\tw3, x0, x2, [x1]"),
        (0xc8a07c22, "cas\tx0, x2, [x1]"),
        (0x48307c3c, "casp\tx16, x17, x28, x29, [x1]"),
        (0xf8e08022, "swpal\tx0, x2, [x1]"),
        (0xb8e00022, "ldaddal\tw0, w2, [x1]"),
        (0xf8602022, "ldeorl\tx0, x2, [x1]"),
        (0x10000000, "adr\tx0, 0x9c <coverage+0x9c>"),
        (0x90000000, "adrp\tx0, 0x0 <coverage>"),
        (0x58000000, "ldr\tx0, 0xa4 <coverage+0xa4>"),
        (0x9c000000, "ldr\tq0, 0xa8 <coverage+0xa8>"),
        (0xd53bd040, "mrs\tx0, TPIDR_EL0"),
        (0xd51bd040, "msr\tTPIDR_EL0, x0"),
        (0xd53bd060, "mrs\tx0, TPIDRRO_EL0"),
        (0xd50b7420, "dc\tzva, x0"),
        (0xd50b7b20, "dc\tcvau, x0"),
        (0xd50b7c20, "dc\tcvap, x0"),
        (0xd50b7520, "ic\tivau, x0"),
        (0x910003e0, "mov\tx0, sp"),
        (0x910083ff, "add\tsp, sp, #0x20"),
        (0xcb2063ff, "sub\tsp, sp, x0"),
        (0xeb2063ff, "cmp\tsp, x0"),
        (0xd61f0000, "br\tx0"),
        (0xd63f0000, "blr\tx0"),
        (0xd65f03c0, "ret"),
        (0x14000000, "b\t0xe4 <coverage+0xe4>"),
        (0x54000000, "b.eq\t0xe8 <coverage+0xe8>"),
        (0xb5000000, "cbnz\tx0, 0xec <coverage+0xec>"),
        (0xb7f80000, "tbnz\tx0, #0x3f, 0xf0 <coverage+0xf0>"),
        (0xd4000001, "svc\t#0"),
        (0xd503205f, "wfe"),
        (0xd503207f, "wfi"),
        (0xd503209f, "sev"),
        (0xd50320bf, "sevl"),
        (0xd503203f, "yield"),
    ];
    for (word, label) in cases {
        let decoded = decode(*word, 0x10000);
        assert!(
            !matches!(decoded.action, Action::Reject(_)),
            "合法编码被拒绝: {label} {word:08x}"
        );
        block::compile(
            GuestPc(0x10000),
            &[*word, 0xd4000001],
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
        )
        .unwrap_or_else(|error| panic!("发射失败: {label} {word:08x}: {error}"));
    }
}
#[test]
fn write_effects_distinguish_sources_flags_status_and_writeback() {
    for (word, registers, sp) in [
        (0x91002040, 1 << 0, false),              // add x0,x2,#8
        (0x8b010120, 1 << 0, false),              // add x0,x9,x1
        (0xf100005f, 0, false),                   // cmp x2,#0
        (0xaa1003e0, 1 << 0, false),              // mov x0,x16
        (0xf9400043, 1 << 3, false),              // ldr x3,[x2]
        (0xf9000043, 0, false),                   // str x3,[x2]
        (0xc8047c43, 1 << 4, false),              // stxr w4,x3,[x2]
        (0xf8408443, (1 << 2) | (1 << 3), false), // ldr x3,[x2],#8
        (0xf80087e3, 0, true),                    // str x3,[sp],#8
        (0x910043ff, 0, true),                    // add sp,sp,#16
        (0x910003e0, 1 << 0, false),              // mov x0,sp
        (0xd61f0120, 0, false),                   // br x9
        (0xd63f0120, 1 << 30, false),             // blr x9
        (0xd51b4210, 0, false),                   // msr nzcv,x16
    ] {
        let decoded = super::decode(word, 0x10000);
        assert_eq!(decoded.writes.bits(), registers, "{word:08x}");
        assert_eq!(decoded.writes_sp, sp, "{word:08x}");
    }
}
