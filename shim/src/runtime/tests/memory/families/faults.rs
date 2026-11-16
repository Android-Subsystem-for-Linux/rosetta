//! 对照独立原生故障的现场，并分别核对允许的内存副作用。
use super::*;

mod cases;
mod native;
use cases::cases;
use native::reference;

#[test]
fn pair_and_simd_protected_page_faults_match_native_state_and_partial_stores() {
    let mut harness = Harness::new("pair-simd-native-fault");
    let mut window = Window::new();
    let initial_memory = window.bytes().to_vec();
    for (index, (case, mut state)) in cases(window.page).into_iter().enumerate() {
        window.reset();
        let (native, native_memory) = reference(index, window.page, &case, &state);
        let before = state.clone();
        let artifact = harness.artifact(case.word);
        let offset = memory_offset(&artifact, case.word);
        let code = harness.publish(case.word, artifact);
        // SAFETY: The fixture owns the live window and leaves its middle page protected.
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

        case.check_fault_registers(index, &before, &state, &native);
        case.check_fault_memory(&before, &initial_memory, &native_memory, window.bytes());
    }
}

impl Case {
    fn check_fault_registers(&self, index: usize, before: &Frame, state: &Frame, native: &[u64]) {
        let mut expected = before.clone();
        expected.pc = PC;
        assert_eq!(native[7], before.flags, "native fault flags: {self:?}");
        if let Some(base) = self.address.base() {
            assert_eq!(
                native[4],
                if base == 31 {
                    before.sp
                } else {
                    before.gpr[base as usize]
                },
                "native fault base must remain uncommitted: {self:?}"
            );
        }
        // Arm DDI0487A.k D1.13.3: load 的基址/索引目的恢复原值，
        // 其他目的为 UNKNOWN。A55 原生可部分更新目的，A78可保留；
        // 不能用精确复刻某个 UNKNOWN 值作验收，也不能掩盖定义的别名。
        let mut unknown = String::new();
        if self.access == Access::Load {
            use std::fmt::Write;
            for (slot, register) in self.payload.registers().iter().copied().enumerate() {
                match self.payload {
                    Payload::Gpr { .. }
                        if register != 31
                            && self.address.base() != Some(register)
                            && !matches!(self.address, Addressing::Register { index, .. } if index == register) =>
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
        architectural_eq(state, &expected);
    }

    fn check_fault_memory(&self, before: &Frame, initial: &[u8], native: &[u8], shim: &[u8]) {
        let mut committed = initial.to_vec();
        if self.access == Access::Store {
            // 给模型补上保护页，便于复用完整写入时的字节计算。
            committed.resize(initial.len() * 2, 0);
            self.after(before, &mut committed);
        }
        // 访问跨页时，保护页故障之前可能已经提交首页面的部分字节。
        for (origin, actual) in [("native", native), ("shim", shim)] {
            assert_eq!(actual.len(), initial.len(), "{origin}: {self:?}");
            for (offset, ((&byte, &old), &new)) in
                actual.iter().zip(initial).zip(&committed).enumerate()
            {
                assert!(
                    byte == old || byte == new,
                    "{origin} byte {offset:#x}: got {byte:#04x}, before {old:#04x}, store {new:#04x}; {self:?}"
                );
            }
        }
    }
}
