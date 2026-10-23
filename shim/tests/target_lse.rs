//! LSE 是显式目标/发布条件，不由离线主机或 guest 承诺隐式启用。
use shim::target::{A64Features, Target, TargetError};
use std::collections::HashSet;

#[test]
fn independent_dit_and_lse_requirements_have_distinct_identity() {
    let mut identities = HashSet::new();
    for (native_dit, guest_dit) in [(false, false), (true, false), (true, true)] {
        for native_lse in [false, true] {
            for guest_lse in [false, true] {
                let value = Target::new(
                    A64Features::new(native_dit, native_lse),
                    A64Features::new(guest_dit, guest_lse),
                );
                if guest_lse && !native_lse {
                    assert_eq!(value, Err(TargetError::GuestLseRequiresNative));
                    continue;
                }
                let target = value.unwrap();
                assert_eq!(target.native().lse(), native_lse);
                assert_eq!(target.guest_a64().lse(), guest_lse);
                assert!(identities.insert(target));
                for actual_dit in [false, true] {
                    for actual_lse in [false, true] {
                        let expected = if native_dit && !actual_dit {
                            Err(TargetError::HostDitUnavailable)
                        } else if native_lse && !actual_lse {
                            Err(TargetError::HostLseUnavailable)
                        } else {
                            Ok(())
                        };
                        assert_eq!(
                            target.validate_host(A64Features::new(actual_dit, actual_lse)),
                            expected
                        );
                        assert!(identities.contains(&target));
                    }
                }
            }
        }
    }
    assert_eq!(identities.len(), 9);
}

#[test]
fn lse_does_not_change_the_guest_pstate_contract() {
    let plain = Target::new(
        A64Features::new(false, false),
        A64Features::new(false, false),
    )
    .unwrap();
    let lse = Target::new(A64Features::new(false, true), A64Features::new(false, true)).unwrap();
    assert_eq!(plain.a64_pstate_mask(), lse.a64_pstate_mask());
    assert_eq!(
        lse.validate_host(A64Features::new(false, false)),
        Err(TargetError::HostLseUnavailable)
    );
}
