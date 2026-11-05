use shim::{
    backend::Compiler,
    frontend,
    ir::{BarrierOp, Operation},
    recovery::Pc,
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

#[test]
fn barriers_keep_all_crm_options_and_real_native_instructions() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    for (base, kind) in [
        (0xd503_30bfu32, BarrierOp::Dmb),
        (0xd503_309f, BarrierOp::Dsb),
        (0xd503_30df, BarrierOp::Isb),
    ] {
        for option in 0..16u8 {
            let word = base | (u32::from(option) << 8);
            let bytes = word.to_le_bytes();
            assert_eq!(
                frontend::a64::decode(&bytes, 0x1000, features)
                    .unwrap()
                    .operation,
                Operation::Barrier { kind, option },
            );
            let artifact = Compiler::compile(
                Source::new(Isa::A64, 0x1000, bytes.as_slice()).unwrap(),
                target,
            )
            .unwrap();
            assert_eq!(
                u32::from_le_bytes(artifact.code()[..4].try_into().unwrap()),
                word
            );
            assert!(artifact.state_points().iter().all(|point| !point.memory));
            let after = artifact
                .state_points()
                .iter()
                .find(|point| point.start <= 4 && 4 < point.end)
                .unwrap();
            // ISB 不再离场：代码修改只在 IC IVAU 处发现。DSB 之后先检查暂存的 IC 行。
            assert!(
                matches!(after.pc, Pc::Guest(0x1004) | Pc::TargetConstant(0x1004)),
                "{word:08x} {:?}",
                after.pc
            );
        }
    }
}

/// DC 与数据屏障之间没有维护出口；DSB 后只检查是否有暂存的 IC 行，没有
/// 时跳过冷出口，按原顺序执行后续 DMB。
#[test]
fn dc_and_data_barriers_do_not_insert_maintenance_exits_between_operations() {
    // dc cvau,x0; dc cvac,x1; dc civac,x2; dc zva,x3; dsb ish; dmb ish.
    let bytes: Vec<_> = [
        0xd50b_7b20u32,
        0xd50b_7a21,
        0xd50b_7e22,
        0xd50b_7423,
        0xd503_3b9f,
        0xd503_3bbf,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let features = A64Features::new(false, false);
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0x1000, bytes).unwrap(),
        Target::new(features, features).unwrap(),
    )
    .unwrap();
    let words: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    assert_eq!(
        words[..9],
        [
            0x8b00_0370,
            0xd50b_7b30,
            0x8b01_0370,
            0xd50b_7a30,
            0x8b02_0370,
            0xd50b_7e30,
            0x8b03_0370,
            0xd50b_7430,
            0xd503_3b9f,
        ]
    );
    // LDR X17,[X28,#IC_COUNT]; CBZ X17,<DMB>。
    assert_eq!(
        words[9],
        0xf940_0000 | ((Frame::IC_COUNT / 8) << 10) | (28 << 5) | 17
    );
    assert_eq!(words[10] & 0xff00_001f, 0xb400_0011);
    let skip = 10 + ((words[10] >> 5) & 0x7ffff) as usize;
    assert_eq!(words[skip], 0xd503_3bbf);
}
