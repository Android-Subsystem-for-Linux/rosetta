//! 显式 Target 的构造、离线使用和执行条件验证，不依赖宿主指令能力。

use shim::target::{A64Features, Target, TargetError};
use std::collections::HashMap;

// 常量求值阶段不能读取 HWCAP；要求 DIT 的离线构造不依赖测试机器。
const OFFLINE_DIT: Target =
    match Target::new(A64Features::new(true, false), A64Features::new(true, false)) {
        Ok(target) => target,
        Err(_) => panic!("valid offline DIT target"),
    };

#[test]
fn construction_checks_all_native_and_guest_dit_combinations() {
    for native in [false, true] {
        for guest in [false, true] {
            let result = Target::new(
                A64Features::new(native, false),
                A64Features::new(guest, false),
            );
            if guest && !native {
                assert_eq!(result, Err(TargetError::GuestDitRequiresNative));
            } else {
                let target = result.unwrap();
                assert_eq!(target.native().dit(), native);
                assert_eq!(target.guest_a64().dit(), guest);
            }
        }
    }
}

#[test]
fn host_validation_neither_downgrades_nor_enables_target_features() {
    for (native, guest) in [(false, false), (true, false), (true, true)] {
        let target = Target::new(
            A64Features::new(native, false),
            A64Features::new(guest, false),
        )
        .unwrap();
        for actual in [false, true] {
            let before = target;
            let result = target.validate_host(A64Features::new(actual, false));
            assert_eq!(
                result,
                if native && !actual {
                    Err(TargetError::HostDitUnavailable)
                } else {
                    Ok(())
                }
            );
            assert_eq!(target, before);
            assert_eq!(target.native().dit(), native);
            assert_eq!(target.guest_a64().dit(), guest);
        }
    }
}

#[test]
fn offline_dit_request_remains_explicit_until_actual_host_validation() {
    assert!(OFFLINE_DIT.native().dit());
    assert!(OFFLINE_DIT.guest_a64().dit());
    assert_eq!(
        OFFLINE_DIT.validate_host(A64Features::new(false, false)),
        Err(TargetError::HostDitUnavailable)
    );
    assert_eq!(
        OFFLINE_DIT.validate_host(A64Features::new(true, false)),
        Ok(())
    );
}

#[test]
fn identity_keeps_native_and_guest_conditions_distinct() {
    let mut entries = HashMap::new();
    for (native, guest) in [(false, false), (true, false), (true, true)] {
        let target = Target::new(
            A64Features::new(native, false),
            A64Features::new(guest, false),
        )
        .unwrap();
        assert_eq!(entries.insert(target, (native, guest)), None);
    }
    assert_eq!(entries.len(), 3);
    assert_eq!(entries.get(&OFFLINE_DIT), Some(&(true, true)));
}

#[test]
fn x64_address_model_is_explicit_and_part_of_the_artifact_target() {
    use shim::{
        backend::Compiler,
        source::{Isa, Source},
        target::X64AddressWidth,
    };
    let features = A64Features::new(false, false);
    let base = Target::new(features, features).unwrap();
    let source = Source::new(Isa::X64, 0x1000, &[0x90][..]).unwrap();
    assert!(Compiler::compile(source.clone(), base).is_err());
    let narrow = base.with_x64_address_width(X64AddressWidth::Bits48);
    let wide = base.with_x64_address_width(X64AddressWidth::Bits57);
    assert_ne!(narrow, wide);
    for target in [narrow, wide] {
        assert_eq!(
            Compiler::compile(source.clone(), target).unwrap().target(),
            target
        );
    }
    for (width, low, high) in [
        (
            X64AddressWidth::Bits48,
            0x0000_7fff_ffff_ffff,
            0xffff_8000_0000_0000,
        ),
        (
            X64AddressWidth::Bits57,
            0x00ff_ffff_ffff_ffff,
            0xff00_0000_0000_0000,
        ),
    ] {
        for address in [0, low, high, u64::MAX] {
            assert!(width.is_canonical(address));
        }
        for address in [low + 1, high - 1] {
            assert!(!width.is_canonical(address));
        }
    }
}
