use shim::target::{A64Features, Target};
use shim::{
    backend::Compiler,
    recovery::{NativeState, Pc},
    source::{Isa, Source},
    state::Frame,
};

#[test]
fn data_abort_restores_current_guest_base_after_native_rn_is_remapped() {
    // ADD X0,X2,#0; LDP X0,X1,[X0]。Frame.X0 是早先的值；生成码
    // 中的当前 X0 已被 ADD 修改，abort 又可能把它改为第一项载入值。
    let source: Vec<_> = [0x9100_0040u32, 0xa940_0400]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0x1000, source).unwrap(),
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap(),
    )
    .unwrap();
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    let mut saved = Frame::new(Isa::A64);
    saved.gpr[0] = 0x1111;
    saved.gpr[2] = 0xff8;
    let mut native = NativeState {
        gpr: saved.gpr,
        sp: 0,
        pc: u64::from(point.start),
        flags: 0,
        q: saved.q,
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    native.gpr[0] = 0x4990_db22_6db4_ff46; // A55 实测第一项可在 abort 时可见。
    native.gpr[16] = 0xff8; // 本纯恢复测试 B=0，真实设备另验证非零 B。
    let recovered = artifact
        .recover(point.start, &native, &saved, true)
        .unwrap();
    assert_eq!(point.pc, Pc::Guest(0x1004));
    assert_eq!(recovered.pc, 0x1004);
    assert_eq!(recovered.gpr[0], 0xff8); // 不得取陈旧 Frame 或已被覆盖的 X0。
    assert_eq!(recovered.gpr[2], 0xff8);
    let committed = artifact.recover(point.end, &native, &saved, false).unwrap();
    assert_eq!(committed.pc, 0x1008);
    assert_eq!(committed.gpr[0], native.gpr[0]); // 成功后不再恢复旧基址。
}
