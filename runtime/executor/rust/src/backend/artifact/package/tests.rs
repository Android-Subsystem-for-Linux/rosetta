use super::*;
use crate::{
    backend::{Compiler, RecoveryTable},
    recovery::Pc,
    target::{A64Features, X64AddressWidth},
};

fn target() -> Target {
    let features = A64Features::new(false, false);
    Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
}

fn a64_artifact() -> Artifact {
    let mut words = vec![0xd503_201fu32; 8];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap()
}

fn package_from(artifact: &Artifact) -> CachedPackage {
    let recovery = artifact.encode_recovery().unwrap();
    CachedPackage::from_compiled(artifact.clone(), recovery).unwrap()
}

#[test]
fn cached_package_round_trips_and_rebases_without_decoding_recovery() {
    let artifact = a64_artifact();
    let bytes = package_from(&artifact).to_bytes().unwrap();
    let source = Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
    let rebased = CachedPackage::from_bytes(&bytes)
        .unwrap()
        .materialize(0x9000, source.clone(), Vec::new(), target())
        .unwrap();
    assert_eq!(rebased.code, artifact.code());
    assert_eq!(rebased.source, source);
    assert_eq!(rebased.entry, 0x9000);
    assert_eq!(rebased.target, target());
    assert_eq!(rebased.deferred, Vec::<u64>::new());
    assert_eq!(rebased.chain_offset, artifact.chain_offset());
    assert_eq!(rebased.exit_slots.len(), artifact.exit_slots().len());
    let table = RecoveryTable::decode(rebased.entry, &rebased.recovery).unwrap();
    assert!(
        table
            .state_points()
            .iter()
            .all(|point| !matches!(point.pc, Pc::Guest(pc) if pc < 0x9000))
    );
    let unaligned = Source::new(Isa::A64, 0x9004, artifact.source().segments()[0].bytes()).unwrap();
    assert_eq!(
        CachedPackage::from_bytes(&bytes)
            .unwrap()
            .materialize(0x9004, unaligned, Vec::new(), target())
            .err(),
        Some("cached package cannot rebase")
    );
}

#[test]
fn cached_package_patches_relocations_and_validates_structure() {
    let mut words = vec![0xd503_201fu32; 8];
    words.push(0x1400_0400);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let artifact =
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
    let raw = package_from(&artifact).to_bytes().unwrap();
    let source = Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
    let rebased = CachedPackage::from_bytes(&raw)
        .unwrap()
        .materialize(0x9000, source, Vec::new(), target())
        .unwrap();
    assert_ne!(rebased.code, artifact.code());

    let base = package_from(&a64_artifact());
    let src = a64_artifact().source().clone();

    let mut bad_chain = base.clone();
    bad_chain.chain_offset = Some(bad_chain.code.len() as u32);
    assert_eq!(
        bad_chain
            .materialize(0x1000, src.clone(), Vec::new(), target())
            .err(),
        Some("invalid cached chain offset")
    );

    let mut bad_resume_oob = base.clone();
    bad_resume_oob
        .atomic_resumes
        .push((0, bad_resume_oob.code.len() as u32));
    assert_eq!(
        bad_resume_oob
            .materialize(0x1000, src.clone(), Vec::new(), target())
            .err(),
        Some("invalid cached atomic resume")
    );

    let mut bad_resume_align = base.clone();
    bad_resume_align.atomic_resumes.push((0, 2));
    assert_eq!(
        bad_resume_align
            .materialize(0x1000, src.clone(), Vec::new(), target())
            .err(),
        Some("invalid cached atomic resume")
    );

    let mut bad_resume_order = base;
    bad_resume_order.atomic_resumes = vec![(4, 0), (4, 4)];
    assert_eq!(
        bad_resume_order
            .materialize(0x1000, src, Vec::new(), target())
            .err(),
        Some("invalid cached atomic resume")
    );
}

#[test]
fn x64_atomic_resumes_round_trip_and_rebase_through_cached_package() {
    // 8 个 NOP + lock xadd [rax], rcx + ret，确保产出非空 atomic_resumes 且 code 偏移 > layouts.len()。
    let mut bytes = vec![0x90; 8];
    bytes.extend_from_slice(&[0xf0, 0x48, 0x0f, 0xc1, 0x08, 0xc3]);
    let artifact = Compiler::compile(
        Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
        target(),
    )
    .unwrap();
    assert!(
        !artifact.atomic_resumes().is_empty(),
        "lock xadd should emit an atomic resume point"
    );
    let raw = package_from(&artifact).to_bytes().unwrap();
    let shifted = Source::new(Isa::X64, 0x9000, bytes).unwrap();
    let rebased = CachedPackage::from_bytes(&raw)
        .unwrap()
        .materialize(0x9000, shifted, Vec::new(), target())
        .unwrap();
    assert_eq!(
        rebased.atomic_resumes.len(),
        artifact.atomic_resumes().len()
    );
    for (&(orig_pc, orig_off), &(new_pc, new_off)) in artifact
        .atomic_resumes()
        .iter()
        .zip(rebased.atomic_resumes.iter())
    {
        assert_eq!(new_pc, orig_pc + 0x8000);
        assert_eq!(new_off, orig_off);
    }
    let table = RecoveryTable::decode(rebased.entry, &rebased.recovery).unwrap();
    assert!(table.layouts().iter().any(|l| {
        l.complete_atomic
            .as_deref()
            .is_some_and(|a| a.pc >= 0x9000 && a.next_pc > a.pc)
    }));
}

#[test]
fn compact_branch_exit_slots_round_trip_and_validate() {
    let mut words = vec![0xd503_201fu32; 4];
    words.push(0x1400_0400); // B +0x1000
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap(),
        target(),
    )
    .unwrap();
    let [branch_slot] = artifact.exit_slots() else {
        panic!("expected one branch exit slot: {:?}", artifact.exit_slots());
    };
    let ExitSlotKind::Branch { vacant } = branch_slot.kind else {
        panic!("expected Branch slot, got {:?}", branch_slot.kind);
    };
    let encoded = package_from(&artifact).to_bytes().unwrap();
    let shifted = Source::new(Isa::A64, 0x9000, bytes).unwrap();
    let materialized = CachedPackage::from_bytes(&encoded)
        .unwrap()
        .materialize(0x9000, shifted, Vec::new(), target())
        .unwrap();
    assert_eq!(
        materialized.exit_slots,
        vec![ExitSlot {
            offset: branch_slot.offset,
            pc: branch_slot.pc + 0x8000,
            kind: ExitSlotKind::Branch { vacant },
            isa: Isa::A64,
        }]
    );

    let pkg = package_from(&artifact);
    let src = artifact.source().clone();
    let reject = |bad: CachedPackage| {
        assert_eq!(
            bad.materialize(0x1000, src.clone(), Vec::new(), target())
                .err(),
            Some("invalid cached exit slot")
        );
    };
    let mut bad_word = pkg.clone();
    let off = branch_slot.offset as usize;
    bad_word.code[off..off + 4].copy_from_slice(&0xd503_201fu32.to_le_bytes());
    reject(bad_word);

    let mut bad_target = pkg.clone();
    bad_target.exit_slots[0].kind = CompactExitSlotKind::Branch {
        vacant: vacant.saturating_sub(4),
    };
    reject(bad_target);

    let mut bad_align = pkg.clone();
    bad_align.exit_slots[0].offset += 2;
    reject(bad_align);

    let mut bad_oob = pkg;
    bad_oob.exit_slots[0].kind = CompactExitSlotKind::Branch {
        vacant: bad_oob.code.len() as u32,
    };
    reject(bad_oob);
}

#[test]
fn compact_call_exit_slots_round_trip_rebase_and_validate() {
    // 8 NOP + x86 CALL +0x1000（length=5），产出 Call 目标槽与紧随其后的 ret_pad Branch 槽。
    let mut bytes = vec![0x90u8; 8];
    bytes.extend_from_slice(&[0xe8, 0x00, 0x10, 0x00, 0x00]);
    let artifact = Compiler::compile(
        Source::new(Isa::X86, 0x1000, bytes.clone()).unwrap(),
        target(),
    )
    .unwrap();
    let call_idx = artifact
        .exit_slots()
        .iter()
        .position(|slot| matches!(slot.kind, ExitSlotKind::Call { .. }))
        .expect("x86 direct CALL must emit Call exit slot");
    let call_slot = artifact.exit_slots()[call_idx];
    let ExitSlotKind::Call { vacant } = call_slot.kind else {
        unreachable!()
    };

    let encoded = package_from(&artifact).to_bytes().unwrap();
    let shifted = Source::new(Isa::X86, 0x9000, bytes.clone()).unwrap();
    let materialized = CachedPackage::from_bytes(&encoded)
        .unwrap()
        .materialize(0x9000, shifted.clone(), Vec::new(), target())
        .unwrap();
    let fresh = Compiler::compile(shifted, target()).unwrap();
    assert_eq!(materialized.code, fresh.code());
    assert_eq!(materialized.exit_slots, fresh.exit_slots());

    let pkg = package_from(&artifact);
    let src = artifact.source().clone();
    let reject = |bad: CachedPackage| {
        assert_eq!(
            bad.materialize(0x1000, src.clone(), Vec::new(), target())
                .err(),
            Some("invalid cached exit slot")
        );
    };
    // 非 BL（替换为 B 同偏移）必须拒绝。
    let mut bad_opcode = pkg.clone();
    let off = call_slot.offset as usize;
    let b_word = ExitSlot::encode_branch(u64::from(call_slot.offset), u64::from(vacant)).unwrap();
    bad_opcode.code[off..off + 4].copy_from_slice(&b_word.to_le_bytes());
    reject(bad_opcode);

    let mut bad_vacant = pkg.clone();
    bad_vacant.exit_slots[call_idx].kind = CompactExitSlotKind::Call {
        vacant: vacant.saturating_sub(4),
    };
    reject(bad_vacant);

    let mut bad_oob = pkg;
    bad_oob.exit_slots[call_idx].kind = CompactExitSlotKind::Call {
        vacant: bad_oob.code.len() as u32,
    };
    reject(bad_oob);
}

#[test]
fn compact_data_exit_slots_round_trip_and_validate() {
    let bridge = crate::source::Bridge {
        pc: 0x1000,
        target: 0x2_0000,
        continuation: 0x1001,
    };
    let reads = crate::source::Reads::new(Vec::new(), Some(bridge)).unwrap();
    let x64_src = Source::new(Isa::X64, 0x1000, &[0xccu8][..])
        .unwrap()
        .with_reads(reads);
    let x64_artifact = Compiler::compile(x64_src.clone(), target()).unwrap();
    let data_slot = x64_artifact
        .exit_slots()
        .iter()
        .copied()
        .find(|slot| slot.kind == ExitSlotKind::Data)
        .expect("folded INT3 must emit a Data exit slot");
    let data_pkg = package_from(&x64_artifact);
    let data_bytes = data_pkg.to_bytes().unwrap();
    let data_mat = CachedPackage::from_bytes(&data_bytes)
        .unwrap()
        .materialize(0x1000, x64_src.clone(), Vec::new(), target())
        .unwrap();
    assert!(data_mat.exit_slots.contains(&data_slot));

    let mut bad_data = data_pkg.clone();
    bad_data.code[data_slot.offset as usize] = 1;
    assert_eq!(
        bad_data
            .materialize(0x1000, x64_src.clone(), Vec::new(), target())
            .err(),
        Some("invalid cached exit slot")
    );

    let mut bad_features = data_pkg;
    bad_features.x64_features = 0x80;
    assert!(
        bad_features
            .materialize(0x1000, x64_src, Vec::new(), target())
            .is_err()
    );
}

#[test]
fn cached_package_rebases_across_aslr_zero_and_nonzero_halfwords() {
    // 落在 39 位 JumpLayout::GUEST_BITS 内的低址、零中半字（bits 31:16 == 0）与全非零 ASLR 基址。
    let bases = [
        0x0000_0000_0000_1000u64,
        0x0000_007a_0000_1000u64,
        0x0000_007f_1234_1000u64,
    ];
    // A64：包含 ADRP、LDR literal、BL 与 B 多种 guest PC 重定位。
    let a64_bytes: Vec<u8> = [
        0x9000_0020u32, // adrp x0, +4096
        0x5800_0061,    // ldr x1, +12
        0x9400_0400,    // bl +0x1000
        0x1400_0800,    // b +0x2000
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    // x64：包含 LEA [rip+disp] 与 CALL rel32 两种 guest PC 重定位。
    let x64_bytes: Vec<u8> = vec![
        0x48, 0x8d, 0x05, 0x20, 0x00, 0x00, 0x00, // lea rax, [rip+0x20]
        0xe8, 0x00, 0x10, 0x00, 0x00, // call +0x1000
    ];
    for (isa, bytes) in [(Isa::A64, a64_bytes), (Isa::X64, x64_bytes)] {
        for &origin in &bases {
            let compiled =
                Compiler::compile(Source::new(isa, origin, bytes.clone()).unwrap(), target())
                    .unwrap();
            assert!(
                !compiled.guest_pc_relocations.is_empty(),
                "{isa:?} sample must emit GuestPcRelocation"
            );
            let raw = package_from(&compiled).to_bytes().unwrap();
            for &dest in &bases {
                let src = Source::new(isa, dest, bytes.clone()).unwrap();
                let rebased = CachedPackage::from_bytes(&raw)
                    .unwrap()
                    .materialize(dest, src.clone(), Vec::new(), target())
                    .expect("ASLR rebase within 48 bits must never fail on zero halfwords");
                let fresh = Compiler::compile(src, target()).unwrap();
                assert_eq!(
                    rebased.code.as_slice(),
                    fresh.code(),
                    "{isa:?} rebase {origin:#x} -> {dest:#x} must match fresh compile"
                );
            }
            // 高 48 位（> GUEST_BITS）同样可跨零中半字成功打补丁，但 57 位目标必须拒绝。
            let high48 = 0x0000_7f12_3456_1000u64;
            let high48_src = Source::new(isa, high48, bytes.clone()).unwrap();
            assert!(
                CachedPackage::from_bytes(&raw)
                    .unwrap()
                    .materialize(high48, high48_src, Vec::new(), target())
                    .is_ok()
            );
            let high57 = 0x0001_0000_0000_1000u64;
            let high57_src = Source::new(isa, high57, bytes.clone()).unwrap();
            assert_eq!(
                CachedPackage::from_bytes(&raw)
                    .unwrap()
                    .materialize(high57, high57_src, Vec::new(), target())
                    .err(),
                Some("cached relocation cannot patch")
            );
        }
    }
}
