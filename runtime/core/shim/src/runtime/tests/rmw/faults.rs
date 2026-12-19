//! 原生 fault 分类、定义的输入别名及窗口投影后的旧基址恢复。
mod native;
mod window;
use super::*;
use window::Window;

#[test]
#[ignore = "requires real FEAT_LSE; execute explicitly on supported device"]
fn rmw_faults_match_native_without_committing_defined_guest_state() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for (index, kind) in OPERATIONS.into_iter().enumerate() {
        for size in 0..4 {
            let fault_kind = (index as u32 + size) % 4;
            for (source, destination, base) in [(0, 1, 2), (16, 17, 28), (0, 1, 1), (0, 0, 1)] {
                let case = Case {
                    kind,
                    size,
                    acquire: true,
                    release: true,
                    source,
                    destination,
                    base,
                };
                let mut window = Window::new(fault_kind);
                let mut state = case.input(INPUT);
                case.set_base(&mut state, window.offset());
                let before = state.clone();
                let native = native::reference(index, size, fault_kind, case, &before);
                let artifact = Fixture::artifact(&[case.word()]);
                let access = artifact
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap()
                    .start as u64;
                let code = fixture.publish(artifact);
                // No allocation/publication after opening the genuine MAPERR hole.
                window.arm();
                let stop = unsafe { fixture.thread.run(&code, &mut state, window.base()) }.unwrap();
                if native[0] == 0 {
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    let mut expected = case.after(&before, window.value());
                    expected.window_base = window.base();
                    assert_eq!(state, expected, "{case:?} kind={fault_kind}");
                    continue;
                }
                let Stop::Fault(fault) = stop else {
                    panic!("{case:?} kind={fault_kind}: {stop:?}");
                };
                assert_eq!(
                    [fault.signal() as u64, fault.code() as u64, fault.address()],
                    native[..3],
                    "{case:?} kind={fault_kind}"
                );
                let mut expected = before.clone();
                expected.window_base = window.base();
                if destination != source
                    && destination != base
                    && !matches!(destination, 16 | 17 | 18 | 27 | 28 | 31)
                {
                    // A64 synchronous-abort load destinations not used as inputs are
                    // UNKNOWN. Keep every defined field strict; do not require a PE's
                    // particular UNKNOWN register value or add a successful-path spill.
                    expected.gpr[destination as usize] = state.gpr[destination as usize];
                }
                assert_eq!(state, expected, "{case:?} kind={fault_kind}");
                assert_eq!(
                    fault.native_pc,
                    Some(code.mapping.execute.as_ptr() as u64 + code.offset as u64 + access)
                );
                if native[6] != 0 {
                    assert_eq!(
                        fault.syndrome.map(|value| value & 0x7f),
                        Some(native[5] & 0x7f)
                    );
                }
                assert!(window.prefix().iter().all(|byte| *byte == 0x87));
                crate::runtime::tests::with_emit_dir(|directory| {
                    std::fs::write(
                        directory.join(format!(
                            "rmw-fault-{index}-{size}-{source}-{destination}-{base}.comparison"
                        )),
                        format!(
                            "native={native:?}\ncase={case:?}\nbefore={before:#?}\nafter={state:#?}\n"
                        ),
                    )
                    .unwrap();
                });
            }
        }
    }
}
