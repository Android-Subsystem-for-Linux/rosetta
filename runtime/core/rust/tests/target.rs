//! 离线编译目标、宿主执行条件与 x64 地址模型。

use shim::{
    backend::Compiler,
    source::{Isa, Source},
    target::{A64Features, Target, TargetError, X64AddressWidth},
};

#[test]
fn guest_features_require_native_support_and_native_features_require_host_support() {
    let neither = A64Features::new(false, false);
    let dit = A64Features::new(true, false);
    let lse = A64Features::new(false, true);
    for (feature, guest_error, host_error) in [
        (
            dit,
            TargetError::GuestDitRequiresNative,
            TargetError::HostDitUnavailable,
        ),
        (
            lse,
            TargetError::GuestLseRequiresNative,
            TargetError::HostLseUnavailable,
        ),
    ] {
        assert_eq!(Target::new(neither, feature), Err(guest_error));
        let native_only = Target::new(feature, neither).unwrap();
        assert_eq!(native_only.validate_host(neither), Err(host_error));
        assert_eq!(native_only.validate_host(feature), Ok(()));
    }
    assert_eq!(
        Target::new(lse, lse).unwrap().a64_pstate_mask(),
        shim::state::Frame::NZCV_MASK
    );
}

#[test]
fn identical_a64_code_keeps_distinct_target_requirements() {
    let neither = A64Features::new(false, false);
    let dit = A64Features::new(true, false);
    let source = Source::new(Isa::A64, 0x1000, &0xd503_201fu32.to_le_bytes()[..]).unwrap();
    let baseline =
        Compiler::compile(source.clone(), Target::new(neither, neither).unwrap()).unwrap();
    let required = Compiler::compile(source, Target::new(dit, neither).unwrap()).unwrap();
    assert_eq!(baseline.code(), required.code());
    assert_eq!(baseline.target().native(), neither);
    assert_eq!(required.target().native(), dit);
    assert_eq!(required.target().guest_a64(), neither);
}

#[test]
fn x64_address_model_is_explicit_and_part_of_the_artifact_target() {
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
