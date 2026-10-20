//! 不先写 DIT 的 guest 程序，独立证明 host=1/guest=0 的入场确实清零。
use super::*;

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn entry_loads_guest_dit_before_any_guest_pstate_write() {
    require_dit();
    let original = RestoreDit::capture();
    let mut arena = Arena::new(65536).unwrap();
    for initial in [false, true] {
        for (read, word) in [(false, 0xd503_201f), (true, 0xd53b_42b0)] {
            let before = input(initial, OPAQUE[0]);
            let name = format!("host-entry-{initial}-read{read}");
            let code = publish(&mut arena, &name, &[word]);
            let mut expected = before.clone();
            expected.pc = PC + 4;
            if read {
                expected.gpr[16] = before.flags & DIT;
            }
            for host_dit in [0, DIT] {
                let mut state = before.clone();
                let mut output = [u64::MAX; 3];
                unsafe {
                    shim_test_dit_raw_host(
                        &mut state,
                        native_address(&code, 0),
                        host_dit,
                        0x5000_0000,
                        output.as_mut_ptr(),
                    )
                };
                let restored = RestoreDit::capture();
                state.host_sp = 0;
                state.entry = 0;
                record(
                    &format!("{name}-host{host_dit:x}"),
                    code.artifact(),
                    &format!("output={output:x?}\nframe={state:#?}"),
                );
                assert_eq!(restored.0, original.0);
                assert_eq!(output, [0x5000_0000, host_dit, before.flags & (NZCV | DIT)]);
                assert_frame(&state, &expected);
            }
        }
    }
}
