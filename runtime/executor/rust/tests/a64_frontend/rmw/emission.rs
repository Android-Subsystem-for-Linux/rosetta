use shim::{
    backend::{Artifact, Compiler},
    recovery::{Location, Pc},
    source::{Isa, Source},
    target::{A64Features, Target},
};

fn artifact(word: u32) -> Artifact {
    let features = A64Features::new(false, true);
    Compiler::compile(
        Source::new(Isa::A64, 0x1000, word.to_le_bytes().to_vec()).unwrap(),
        Target::new(features, features).unwrap(),
    )
    .unwrap()
}

#[test]
fn ordinary_helper_swp_retains_two_word_hot_body() {
    let code = artifact(0xb860_8020); // SWPL W0,W0,[X1].
    assert_eq!(
        &code.code()[..8],
        &[0x70, 0x03, 0x01, 0x8b, 0x00, 0x82, 0x60, 0xb8]
    );
    let access = code
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    assert_eq!(
        (access.start, access.end, access.pc),
        (4, 8, Pc::Guest(0x1000))
    );
}

#[test]
fn native_word_keeps_zero_register_identity_and_ar_for_every_operation() {
    for opcode in 0..9 {
        for order in 0..4 {
            for (rs, rt) in [(0, 1), (16, 17), (31, 0), (0, 31), (31, 31)] {
                let source = 0xf820_0040 | (opcode << 12) | (order << 22) | (rs << 16) | rt;
                let code = artifact(source);
                let point = code
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap();
                let word = u32::from_le_bytes(
                    code.code()[point.start as usize..point.end as usize]
                        .try_into()
                        .unwrap(),
                );
                assert_eq!(word & 0xffe0_fc00, source & 0xffe0_fc00);
                if rs == 31 {
                    assert_eq!((word >> 16) & 31, 31);
                }
                if rt == 31 {
                    assert_eq!(word & 31, 31);
                }
                assert_eq!((word >> 5) & 31, 16);
            }
        }
    }
}

#[test]
fn projected_destination_base_alias_has_only_a_fault_recovery_binding() {
    let code = artifact(0xf820_0021); // LDADD X0,X1,[X1].
    assert_eq!(
        code.state_points()
            .iter()
            .filter(|point| point.memory)
            .count(),
        1
    );
    let access = code
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    assert_eq!(access.start, 4, "no successful-path spill");
    assert!(
        code.layouts()[access.layout as usize]
            .bindings
            .iter()
            .any(|binding| binding.register == shim::ir::Register::Gpr(1)
                && binding.location == Location::GuestAddress(16))
    );
    let after = code
        .state_points()
        .iter()
        .find(|point| point.start == access.end)
        .unwrap();
    assert_eq!(after.pc, Pc::TargetConstant(0x1004));
    assert!(
        !code.layouts()[after.layout as usize]
            .bindings
            .iter()
            .any(|binding| binding.location == Location::GuestAddress(16))
    );
}
