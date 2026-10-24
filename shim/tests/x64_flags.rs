//! 任意入口条件的编译与恢复契约；执行结果由 A64 真机用例独立核对。
use shim::{
    backend::{Artifact, Compiler},
    recovery::{NativeState, Pc},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth},
};

fn compile(bytes: &[u8]) -> Artifact {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), target).unwrap()
}

#[test]
fn every_condition_compiles_at_entry_and_at_a_real_control_flow_merge() {
    for condition in 0..16 {
        for prefix in [&[][..], &[0x48, 0x01, 0xd8, 0xeb, 0][..]] {
            let mut bytes = prefix.to_vec();
            bytes.extend([0x70 | condition, 0x10]);
            let artifact = compile(&bytes);
            assert!(
                artifact
                    .state_points()
                    .iter()
                    .any(|point| point.pc == Pc::Guest(0x1000 + prefix.len() as u64))
            );
            for word in artifact.code().as_chunks::<4>().0 {
                let word = u32::from_le_bytes(*word);
                assert_ne!(
                    word & 0xfc00_0000,
                    0x9400_0000,
                    "no external condition helper"
                );
                assert_ne!(
                    word & 0xffff_fc1f,
                    0xd63f_0000,
                    "no indirect condition helper"
                );
            }
        }
    }
}

#[test]
fn known_comparison_keeps_its_direct_native_condition_branch() {
    let artifact = compile(&[0x48, 0x39, 0xd8, 0x74, 0x10]);
    let point = artifact
        .state_points()
        .iter()
        .find(|point| {
            point.pc == Pc::Guest(0x1003)
                && artifact.layouts()[point.layout as usize]
                    .complete_binary
                    .is_none()
        })
        .unwrap();
    let offset = point.start as usize;
    let word = u32::from_le_bytes(artifact.code()[offset..offset + 4].try_into().unwrap());
    assert_eq!(word & 0xff00_001f, 0x5400_0000); // B.EQ with a resolved displacement.
}

#[test]
fn unknown_condition_targets_use_the_existing_long_branch_layout() {
    for condition in 0..16 {
        let count = 9000u32;
        let mut bytes = vec![0x0f, 0x80 | condition];
        bytes.extend((count * 3).to_le_bytes());
        for _ in 0..=count {
            bytes.extend([0x48, 0x89, 0xd8]);
        }
        let artifact = compile(&bytes);
        let destination = 0x1006 + u64::from(count * 3);
        let target = artifact
            .state_points()
            .iter()
            .find(|point| point.pc == Pc::Guest(destination))
            .unwrap()
            .start;
        assert!(target > 32768);
        assert_eq!(artifact.instruction_count(), count as usize + 2);
    }
}

#[test]
fn unknown_conditions_recover_flags_from_the_single_deferred_record() {
    for condition in 0..16 {
        let artifact = compile(&[0x70 | condition, 0x10]);
        let mut saved = Frame::new(Isa::X64);
        saved.pc = 0x1000;
        saved.flags = 0x202;
        saved.gpr = core::array::from_fn(|index| 0x1000_0000 + index as u64);
        let mut native = NativeState {
            gpr: saved.gpr,
            sp: 0xdead_0000,
            pc: 0,
            flags: 0xf000_0000,
            q: saved.q,
            fpcr: saved.fpcr,
            fpsr: saved.fpsr,
            syndrome: None,
        };
        native.gpr[19..23].copy_from_slice(&[u64::MAX, 1, 0, 25]);
        for point in artifact
            .state_points()
            .iter()
            .filter(|point| point.pc == Pc::Guest(0x1000))
        {
            assert!(!point.memory);
            for offset in (point.start..point.end).step_by(4) {
                native.gpr[16] = u64::from(offset);
                native.gpr[17] = !u64::from(offset);
                let recovered = artifact.recover(offset, &native, &saved).unwrap();
                assert_eq!(recovered.gpr, saved.gpr);
                assert_eq!(recovered.flags, 0x257);
                assert_eq!(recovered.deferred, [0; 4]);
                assert_eq!(recovered.pc, 0x1000);
                assert_eq!(recovered.q, saved.q);
                assert_eq!(recovered.sp, saved.sp);
            }
        }
    }
}
