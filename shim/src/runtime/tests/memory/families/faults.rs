//! 实际 shim 故障必须与独立原生的现场和部分 store 可见字节一致。
use super::*;

mod cases;
mod native;
use cases::cases;
use native::reference;

#[test]
fn pair_and_simd_protected_page_faults_match_native_state_and_partial_stores() {
    let mut harness = Harness::new("pair-simd-native-fault");
    let mut window = Window::new();
    for (index, (case, mut state)) in cases(window.page).into_iter().enumerate() {
        window.reset();
        let (native, native_memory) = reference(index, window.page, &case, &state);
        let before = state.clone();
        let mut expected = before.clone();
        expected.pc = PC;
        assert_eq!(native[7], state.flags, "native fault flags: {case:?}");
        expected.flags = native[7];
        if let Some(base) = case.address.base() {
            assert_eq!(
                native[4],
                if base == 31 {
                    state.sp
                } else {
                    state.gpr[base as usize]
                },
                "native fault base must remain uncommitted: {case:?}"
            );
            set_base(&mut expected, base, native[4]);
        }
        let artifact = harness.artifact(case.word);
        let offset = memory_offset(&artifact, case.word);
        let code = harness.publish(case.word, artifact);
        let Stop::Fault(fault) =
            unsafe { harness.thread.run(&code, &mut state, window.base as u64) }.unwrap()
        else {
            panic!("expected protected page fault: {case:?}")
        };
        assert_eq!(
            [fault.signal() as u64, fault.code() as u64, fault.address()],
            native[1..4],
            "{case:?}"
        );
        assert_eq!(
            fault.native_pc,
            Some(code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64),
            "shim fault must occur at the real memory word"
        );
        // Arm DDI0487A.k D1.13.3: load 的基址/索引目的恢复原值，
        // 其他目的为 UNKNOWN。A55 原生可部分更新目的，A78可保留；
        // 不能用精确复刻某个 UNKNOWN 值作验收，也不能掩盖定义的别名。
        let mut unknown = String::new();
        if case.access == Access::Load {
            use std::fmt::Write;
            for (slot, register) in case.payload.registers().iter().copied().enumerate() {
                match case.payload {
                    Payload::Gpr { .. }
                        if register != 31
                            && case.address.base() != Some(register)
                            && !matches!(case.address, Addressing::Register { index, .. } if index == register) =>
                    {
                        writeln!(
                            unknown,
                            "UNKNOWN X{register}: native={:#x} shim={:#x} before={:#x}",
                            native[5 + slot],
                            state.gpr[register as usize],
                            before.gpr[register as usize]
                        )
                        .unwrap();
                        expected.gpr[register as usize] = state.gpr[register as usize];
                    }
                    Payload::Simd { .. } => {
                        writeln!(unknown, "UNKNOWN Q{register}: native={:016x}{:016x} shim={:02x?} before={:02x?}", native[9 + slot * 2], native[8 + slot * 2], state.q[register as usize], before.q[register as usize]).unwrap();
                        expected.q[register as usize] = state.q[register as usize];
                    }
                    _ => {} // 基址目的仍严格比较原值，不能按 UNKNOWN 排除。
                }
            }
        }
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            std::fs::write(
                std::path::Path::new(&directory)
                    .join(format!("pair-simd-native-{index}.comparison")),
                unknown,
            )
            .unwrap();
        }
        architectural_eq(&state, &expected);
        assert_eq!(
            window.bytes(),
            native_memory,
            "native partial store: {case:?}"
        );
    }
}
