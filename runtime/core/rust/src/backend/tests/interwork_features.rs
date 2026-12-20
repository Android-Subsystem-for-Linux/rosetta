//! D3a/D3b 后端特性位图、持久缓存包传播与 x64 PLT 穿透发射测试。
use super::*;
use crate::{
    backend::{ExitSlotKind, artifact::CachedPackage},
    source::{Bridge, Reads},
};
use std::sync::Arc;

fn compile_x64(pc: u64, bytes: &[u8]) -> Artifact {
    Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), x64_target()).unwrap()
}

fn round_trip_package(artifact: &Artifact) -> u8 {
    let recovery = artifact.encode_recovery().unwrap();
    let encoded = CachedPackage::from_compiled(artifact.clone(), recovery)
        .unwrap()
        .to_bytes()
        .unwrap();
    CachedPackage::from_bytes(&encoded)
        .unwrap()
        .materialize(
            artifact.entry(),
            artifact.source().clone(),
            Vec::new(),
            artifact.target(),
        )
        .unwrap()
        .x64_features
}

#[test]
fn x64_features_classify_ymm_x87_mmx_and_round_trip_through_cached_package() {
    const CASES: &[(&str, &[u8], u8)] = &[
        (
            "gpr_and_sse_only",
            &[0x48, 0x01, 0xd8, 0x0f, 0x58, 0xc1, 0xc3],
            0,
        ),
        (
            "vex128_clears_upper_only",
            &[0xc5, 0xf8, 0x58, 0xc1, 0xc3],
            0,
        ),
        (
            "vex256_alu",
            &[0xc5, 0xfc, 0x58, 0xc1, 0xc3],
            Frame::X64_FEATURE_YMM,
        ),
        (
            "vex256_memory",
            &[0xc5, 0xfe, 0x6f, 0x00, 0xc3],
            Frame::X64_FEATURE_YMM,
        ),
        (
            "vextractf128_reads_upper",
            &[0xc4, 0xe3, 0x7d, 0x19, 0xd1, 0x01, 0xc3],
            Frame::X64_FEATURE_YMM,
        ),
        ("x87_fld1", &[0xd9, 0xe8, 0xc3], Frame::X64_FEATURE_X87),
        (
            "mmx_paddq",
            &[0x0f, 0xd4, 0xc1, 0xc3],
            Frame::X64_FEATURE_X87,
        ),
        ("fxsave", &[0x0f, 0xae, 0x00, 0xc3], Frame::X64_FEATURE_X87),
        (
            "xsave",
            &[0x0f, 0xae, 0x20, 0xc3],
            Frame::X64_FEATURE_YMM | Frame::X64_FEATURE_X87,
        ),
    ];

    for &(name, bytes, expected) in CASES {
        let artifact = compile_x64(0x1000, bytes);
        assert_eq!(artifact.x64_features(), expected, "fresh compile: {name}");
        assert_eq!(
            round_trip_package(&artifact),
            expected,
            "cached package: {name}"
        );
    }

    let a64 = Compiler::compile(
        Source::new(Isa::A64, 0x1000, 0xd65f_03c0u32.to_le_bytes()).unwrap(),
        x64_target(),
    )
    .unwrap();
    assert_eq!(a64.x64_features(), 0);
}

#[test]
fn x64_plt_jump_with_folded_bridge_emits_bridge_direct_while_call_does_not() {
    const PLT_PC: u64 = 0x1000;
    const GOT_ADDR: u64 = 0x9000;
    const BRIDGE_PC: u64 = 0x2000;
    const A64_TARGET: u64 = 0x30000;

    let compile_plt = |bytes: &[u8]| {
        let bridge = Some(Bridge {
            pc: BRIDGE_PC,
            target: A64_TARGET,
            continuation: BRIDGE_PC + 1,
        });
        let reads =
            Reads::new(vec![(GOT_ADDR, Arc::from(BRIDGE_PC.to_le_bytes()))], bridge).unwrap();
        let source = Source::new(Isa::X64, PLT_PC, bytes)
            .unwrap()
            .with_reads(reads);
        Compiler::compile(source, x64_target()).unwrap()
    };

    let classic_disp = (GOT_ADDR - (PLT_PC + 6)) as u32;
    let mut classic = [0xff, 0x25, 0, 0, 0, 0];
    classic[2..6].copy_from_slice(&classic_disp.to_le_bytes());
    let classic_artifact = compile_plt(&classic);
    assert!(classic_artifact.exit_slots().iter().any(|slot| {
        slot.isa == Isa::A64 && slot.pc == A64_TARGET && slot.kind == ExitSlotKind::Data
    }));
    assert!(
        classic_artifact
            .exit_slots()
            .iter()
            .all(|slot| !(slot.isa == Isa::X64 && slot.pc == BRIDGE_PC))
    );

    let cet_disp = (GOT_ADDR - (PLT_PC + 10)) as u32;
    let mut cet = [0xf3, 0x0f, 0x1e, 0xfa, 0xff, 0x25, 0, 0, 0, 0];
    cet[6..10].copy_from_slice(&cet_disp.to_le_bytes());
    let cet_artifact = compile_plt(&cet);
    assert!(cet_artifact.exit_slots().iter().any(|slot| {
        slot.isa == Isa::A64 && slot.pc == A64_TARGET && slot.kind == ExitSlotKind::Data
    }));

    // `call [rip + disp32]` 须压栈返回地址，绝不穿透为 `INTERWORK_BRIDGE_DIRECT`。
    let mut call = [0xff, 0x15, 0, 0, 0, 0];
    call[2..6].copy_from_slice(&classic_disp.to_le_bytes());
    let call_artifact = compile_plt(&call);
    assert!(
        call_artifact
            .exit_slots()
            .iter()
            .any(|slot| slot.isa == Isa::X64 && slot.pc == BRIDGE_PC)
    );
    assert!(
        call_artifact
            .exit_slots()
            .iter()
            .all(|slot| slot.kind != ExitSlotKind::Data)
    );
}
