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

#[test]
fn a64_resident_alias_self_load_recovers_and_updates_invalidate_mapped_base() {
    // X27 出现 4 次，晋升为普通区域驻留别名（载入首个空闲 GPR X0）。
    // 0x1000: LDR X27, [X27, #8]   -> 直写载体 X0，abort 时由 X16 减窗口恢复旧 X27
    // 0x1004: ADD X27, X27, #16    -> 改写 X0，必须失效 a64_mapped_base
    // 0x1008: LDR X1, [X27, #8]    -> 必须重新计算 ADD X16, X27, X0
    // 0x100c: LDRSB X2, [X27], #1  -> 驻留别名后索引直用 [X27, X0] + ADD X0, X0, #1
    let words: [u32; 4] = [0xf940_077b, 0x9100_437b, 0xf940_0761, 0x3880_1762];
    let source: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0x1000, source).unwrap(),
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap(),
    )
    .unwrap();
    let code_words: Vec<u32> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // 载体 X0 存回 Frame 后载入 X27；两次 [X27, #8] 中间因 ADD X27 必须有两次 ADD X16, X27, X0。
    let add_x16_x27_x0 = 0x8b00_0370u32;
    assert_eq!(
        code_words.iter().filter(|&&w| w == add_x16_x27_x0).count(),
        2,
        "{code_words:08x?}"
    );
    // 第一条 LDR X27, [X27, #8] 直接编码为 LDR X0, [X16, #8]（不经 x17 中转）。
    assert!(code_words.contains(&0xf940_0600), "{code_words:08x?}");
    // 后索引 LDRSB X2, [X27], #1 编码为 LDRSB X2, [X27, X0] + ADD X0, X0, #1。
    assert!(code_words.contains(&0x38a0_6b62), "{code_words:08x?}");
    assert!(code_words.contains(&0x9100_0400), "{code_words:08x?}");

    // 验证第一条 LDR X27, [X27, #8] 触发 Data Abort 且 X0 被置 UNKNOWN 时精确恢复旧 X27。
    let first_mem = artifact
        .state_points()
        .iter()
        .find(|point| point.memory && point.pc == Pc::Guest(0x1000))
        .unwrap();
    let mut saved = Frame::new(Isa::A64);
    saved.gpr[0] = 0xdead_beef;
    saved.gpr[27] = 0x1111;
    let mut native = NativeState {
        gpr: saved.gpr,
        sp: 0,
        pc: u64::from(first_mem.start),
        flags: 0,
        q: saved.q,
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    native.gpr[0] = 0xbad0_bad0_bad0_bad0; // 模拟 Data Abort 覆盖载体 X0
    native.gpr[16] = 0x4000; // B=0 时 X16 即旧 X27
    let recovered = artifact
        .recover(first_mem.start, &native, &saved, true)
        .unwrap();
    assert_eq!(recovered.pc, 0x1000);
    assert_eq!(recovered.gpr[0], 0xdead_beef); // X0 从 Frame 恢复原客体值
    assert_eq!(recovered.gpr[27], 0x4000); // X27 从 X16 - B 精确恢复
}
