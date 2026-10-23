//! 对原生独占区域每个发射词注入真实 BRK，不恢复执行或重复 store 副作用。
mod model;
mod probe;
mod scenario;
mod sites;

use super::*;
use model::Model;
use probe::Probe;
use scenario::Scenario;
use sites::{Phase, Sites};

#[test]
fn every_reachable_alias_and_exclusive_word_recovers_the_complete_guest_state() {
    if Fixture::child(
        "recovery::every_reachable_alias_and_exclusive_word_recovers_the_complete_guest_state",
    ) {
        return;
    }
    let mut probe = Probe::new();
    for scenario in [
        Scenario::Gpr,
        Scenario::Stack,
        Scenario::Vectors,
        Scenario::Middle,
    ] {
        let artifact = scenario.artifact();
        let sites = Sites::new(&artifact, scenario);
        let model = Model::new(scenario);
        probe.reset();
        let (value, status) = Native::update(3, true, true, probe.address(), MASK);
        assert_eq!((value, status), (INITIAL | MASK, 0));
        let (mut captured, mut unreachable, mut exact, mut model_only) = (0, 0, 0, 0);
        for offset in (0..artifact.code().len()).step_by(4) {
            // 每个词使用全新 Frame/重置页；从不重试已执行过的 store。
            probe.reset();
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = probe.publish(trapped);
            let mut state = scenario.input();
            let stop = probe.run(&code, &mut state);
            let stored = probe.stored();
            match stop {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{scenario:?} offset={offset}"
                    );
                    assert_eq!(fault.address(), state.pc);
                    assert_eq!(
                        fault.native_pc,
                        Some(
                            code.mapping.execute.as_ptr() as u64
                                + code.offset as u64
                                + offset as u64
                        )
                    );
                    model.assert_state(&state, stored, probe.base());
                    if let Some(phase) = sites.phase(offset) {
                        model.assert_phase(&state, stored, phase, probe.base());
                        exact += 1;
                    } else {
                        model_only += 1;
                    }
                    captured += 1;
                }
                Stop::Boundary(kind) => {
                    // 注入点确实未执行，不计为捕获通过。
                    assert_eq!(kind, scenario.exit());
                    model.assert_phase(&state, stored, Phase::Finished, probe.base());
                    unreachable += 1;
                }
                other => panic!("{scenario:?} offset={offset}: {other:?}"),
            }
            probe.record(scenario, offset, &state, stop, stored);
        }
        assert!(captured > 12 && exact > 4, "{scenario:?}");
        assert_eq!(captured + unreachable, artifact.code().len() / 4);
        assert_eq!(exact + model_only, captured);
        eprintln!(
            "exclusive BRK {scenario:?}: attempted={} captured={captured} unreachable={unreachable}; independent-PC={exact}, source-model-only={model_only}; full GP/SP/Q/TLS/NZCV/FP and page contents checked",
            captured + unreachable
        );
    }
    Fixture::complete();
}
