//! CAS 发射必须保留单条原子提交、真实 ZR 编码和逐阶段恢复记录。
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
fn ordinary_cas_is_one_address_add_and_one_unchanged_atomic() {
    let code = artifact(0xc8a0_7c41);
    assert_eq!(
        &code.code()[..8],
        &[0x70, 0x03, 0x02, 0x8b, 0x01, 0x7e, 0xa0, 0xc8]
    );
    let accesses: Vec<_> = code
        .state_points()
        .iter()
        .filter(|point| point.memory)
        .collect();
    assert_eq!(accesses.len(), 1);
    assert_eq!(
        (accesses[0].start, accesses[0].end, accesses[0].pc),
        (4, 8, Pc::Guest(0x1000))
    );
    assert_eq!(
        code.state_points()
            .iter()
            .find(|point| point.start == 8)
            .unwrap()
            .pc,
        Pc::TargetConstant(0x1004)
    );
}

#[test]
fn zero_registers_and_ar_bits_survive_physical_operand_selection() {
    for rs in [0, 16, 31] {
        for rt in [1, 17, 31] {
            for ordering in [0, 0x400000, 0x8000, 0x408000] {
                let source = 0xc8a0_7c00 | ordering | (rs << 16) | (2 << 5) | rt;
                let code = artifact(source);
                let point = code
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap();
                assert_eq!(point.end - point.start, 4);
                let native = u32::from_le_bytes(
                    code.code()[point.start as usize..point.end as usize]
                        .try_into()
                        .unwrap(),
                );
                assert_eq!(native & 0xffe0_fc00, source & 0xffe0_fc00);
                assert_eq!((native >> 16) & 31, if rs == 16 { 17 } else { rs });
                if rt == 31 {
                    assert_eq!(native & 31, 31);
                }
                assert_eq!((native >> 5) & 31, 16);
            }
        }
    }
}

#[test]
fn dual_protected_operands_have_separate_original_and_committed_recovery() {
    let code = artifact(0xc8b0_7f91); // CAS x16,x17,[x28].
    let access = code
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    let before = &code.layouts()[access.layout as usize];
    assert!(
        before
            .bindings
            .iter()
            .any(|binding| matches!(binding.location, Location::Frame(_)))
    );
    let after = code
        .state_points()
        .iter()
        .find(|point| point.start == access.end)
        .unwrap();
    assert_eq!(after.pc, Pc::Guest(0x1004));
    assert!(
        code.layouts()[after.layout as usize]
            .bindings
            .iter()
            .any(|binding| {
                binding.register == shim::ir::Register::Gpr(16)
                    && binding.location == Location::Hardware(17)
            })
    );
}
