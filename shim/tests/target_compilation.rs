//! 编译目标是产物身份；离线编译不把构造的目标当作当前宿主能力。
use shim::{
    backend::Compiler,
    source::{Isa, Source},
    target::{A64Features, Target},
};

#[test]
fn equal_code_does_not_erase_distinct_native_target_conditions() {
    let source = Source::new(Isa::A64, 0x1000, &0xd503_201fu32.to_le_bytes()[..]).unwrap();
    let compile = |dit| {
        Compiler::compile(
            source.clone(),
            Target::new(A64Features::new(dit, false), A64Features::new(false, false)).unwrap(),
        )
        .unwrap()
    };
    let baseline = compile(false);
    let required = compile(true);
    assert_eq!(baseline.code(), required.code());
    assert_eq!(baseline.state_points(), required.state_points());
    assert_eq!(baseline.source(), required.source());
    assert_ne!(baseline.target(), required.target());
    assert!(required.target().native().dit());
    assert!(!required.target().guest_a64().dit());
}

#[test]
fn offline_guest_dit_compilation_retains_its_native_execution_requirement() {
    let target = Target::new(A64Features::new(true, false), A64Features::new(true, false))
        .unwrap()
        .with_x64_address_width(shim::target::X64AddressWidth::Bits48);
    for (isa, bytes) in [
        (Isa::A64, &0xd503_201fu32.to_le_bytes()[..]),
        (Isa::X64, &[0x90][..]),
    ] {
        let source = Source::new(isa, 0x1000, bytes).unwrap();
        let artifact = Compiler::compile(source, target).unwrap();
        assert_eq!(artifact.target(), target);
        assert!(artifact.target().native().dit());
        assert!(artifact.target().guest_a64().dit());
    }
}
