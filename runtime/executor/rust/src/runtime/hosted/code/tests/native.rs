use super::*;
use crate::runtime::{RunControl, arena::LinkSite, memory::AddressSpace};

struct Catalog {
    _execution: crate::runtime::ExecutionThread,
    space: AddressSpace,
    code: Code,
    control: RunControl,
}

impl Catalog {
    fn new() -> Self {
        let features = A64Features::new(false, false);
        Self {
            _execution: source_thread(),
            space: segments::space(&[0x1000, 0x2000]),
            code: Code::new(
                Target::new(features, features).unwrap(),
                Code::ARENA_BYTES,
                None,
            )
            .unwrap(),
            control: RunControl::default(),
        }
    }

    fn publish(&mut self, pc: u64, word: u32) -> Arc<Executable> {
        segments::words(&self.space, pc, &[word]);
        let source = Source::new(Isa::A64, pc, self.space.read_code(pc, 4).unwrap()).unwrap();
        let block = Block::linear(source, A64Features::new(false, false)).unwrap();
        self.code.publish(block).unwrap()
    }

    /// 只借用 code 与 space：调用方同时持有 control 的执行许可。
    fn admit(code: &mut Code, space: &AddressSpace, executable: &Arc<Executable>) {
        assert!(unsafe { Code::runnable(space, executable) });
        code.admit_native(executable).unwrap();
    }

    fn slot(&self, pc: u64) -> u64 {
        self.code.tables().get(Isa::A64, pc)
    }
}

#[test]
fn constant_exit_slots_follow_admission_and_withdrawal() {
    let mut catalog = Catalog::new();
    // B 0x2000：先于目标发布的调用方。
    let _early = catalog.publish(0x1000, 0x1400_0400);
    let LinkSite::Branch {
        offset: early_slot,
        vacant: early_vacant,
    } = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[0]
    else {
        panic!("same-ISA constant exit must be a Branch site");
    };
    let target = catalog.publish(0x2000, 0xd503_201f);
    assert_eq!(
        catalog.code.arena.read_branch_target(early_slot),
        early_vacant
    );
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(
        catalog.code.arena.read_branch_target(early_slot),
        target.native_entry()
    );
    drop(permit);
    // 目标准入之后发布的调用方在发布时即原地写为跳往入口的 B。
    let _late = catalog.publish(0x1008, 0x1400_03fe);
    let LinkSite::Branch {
        offset: late_slot,
        vacant: late_vacant,
    } = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[1]
    else {
        panic!("same-ISA constant exit must be a Branch site");
    };
    assert_eq!(
        catalog.code.arena.read_branch_target(late_slot),
        target.native_entry()
    );

    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(
        (
            catalog.code.arena.read_branch_target(early_slot),
            catalog.code.arena.read_branch_target(late_slot)
        ),
        (early_vacant, late_vacant)
    );
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(
        catalog.code.arena.read_branch_target(late_slot),
        target.native_entry()
    );
    drop(permit);

    // 来源改变后撤销；指向别的产物的槽不受影响。
    segments::words(&catalog.space, 0x2000, &[0x9100_0800]);
    assert!(unsafe { catalog.code.validate(&catalog.space, 0x2000, Isa::A64) }.is_none());
    assert_eq!(
        (
            catalog.code.arena.read_branch_target(early_slot),
            catalog.code.arena.read_branch_target(late_slot)
        ),
        (early_vacant, late_vacant)
    );
}

#[test]
fn cross_isa_exit_slots_track_a64_target_admission_and_withdrawal() {
    use crate::source::{Bridge, Reads};
    let features = A64Features::new(false, false);
    let mut catalog = Catalog {
        _execution: source_thread(),
        space: segments::space(&[0x1000, 0x2000]),
        code: Code::new(
            Target::new(features, features)
                .unwrap()
                .with_x64_address_width(crate::target::X64AddressWidth::Bits48),
            Code::ARENA_BYTES,
            None,
        )
        .unwrap(),
        control: RunControl::default(),
    };
    let reads = Reads::new(
        vec![],
        Some(Bridge {
            pc: 0x1000,
            target: 0x2000,
            continuation: 0x1001,
        }),
    )
    .unwrap();
    let x64_source = Source::new(Isa::X64, 0x1000, [0xccu8].as_slice())
        .unwrap()
        .with_reads(reads);
    let x64_block = Block::linear(x64_source, features).unwrap();
    let _caller = catalog.code.publish(x64_block).unwrap();
    let LinkSite::Data { offset: slot } = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[0]
    else {
        panic!("cross-ISA raw exit slot must remain a Data site");
    };
    assert_eq!(catalog.code.arena.read_data_slot(slot), 0);

    let target = catalog.publish(0x2000, 0xd65f_03c0);
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(
        catalog.code.arena.read_data_slot(slot),
        target.native_entry()
    );
    drop(permit);

    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(catalog.code.arena.read_data_slot(slot), 0);
}

#[test]
fn with_trap_on_branch_exit_slot_is_never_overwritten_by_publish_admit_or_withdraw() {
    const BRK: u32 = 0xd420_0000;
    let mut catalog = Catalog::new();
    let features = A64Features::new(false, false);
    let target_cfg = Target::new(features, features).unwrap();
    let target = catalog.publish(0x2000, 0xd503_201f);

    // 构造 `B 0x2000`，在其 Branch 出口位点放置 BRK 陷阱。
    let caller_source = Source::new(Isa::A64, 0x1000, 0x1400_0400u32.to_le_bytes()).unwrap();
    let caller_artifact = Compiler::compile(caller_source, target_cfg).unwrap();
    let branch_offset = caller_artifact.exit_slots()[0].offset as usize;
    let trapped = caller_artifact.with_trap(branch_offset);

    // 情况 1：发布时目标未准入，随后准入与撤下，BRK 均不得被覆盖或登记。
    let before = catalog.code.arena.publish(&trapped).unwrap();
    let before_off = before.offset + branch_offset;
    assert_eq!(catalog.code.arena.read_word(before_off), BRK);
    assert!(
        catalog
            .code
            .arena
            .exit_slots_for(Isa::A64, 0x2000)
            .is_empty()
    );

    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    drop(permit);
    assert_eq!(catalog.code.arena.read_word(before_off), BRK);

    // 情况 2：目标已准入后再发布带 BRK 的产物，publish_with 不得把 BRK 改写为 B target。
    let after = catalog.code.arena.publish(&trapped).unwrap();
    let after_off = after.offset + branch_offset;
    assert_eq!(catalog.code.arena.read_word(after_off), BRK);
    assert!(
        catalog
            .code
            .arena
            .exit_slots_for(Isa::A64, 0x2000)
            .is_empty()
    );

    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(catalog.code.arena.read_word(before_off), BRK);
    assert_eq!(catalog.code.arena.read_word(after_off), BRK);
}

#[test]
fn batched_unadmit_restores_multiple_branch_targets_to_vacant() {
    let mut catalog = Catalog::new();
    let _c1 = catalog.publish(0x1000, 0x1400_0400); // B 0x2000
    let _c2 = catalog.publish(0x1008, 0x1400_03ff); // B 0x2004
    let LinkSite::Branch {
        offset: s1,
        vacant: v1,
    } = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[0]
    else {
        panic!("expected Branch site for 0x2000");
    };
    let LinkSite::Branch {
        offset: s2,
        vacant: v2,
    } = catalog.code.arena.exit_slots_for(Isa::A64, 0x2004)[0]
    else {
        panic!("expected Branch site for 0x2004");
    };
    let t1 = catalog.publish(0x2000, 0xd503_201f);
    let t2 = catalog.publish(0x2004, 0x9100_0400);
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &t1);
    Catalog::admit(&mut catalog.code, &catalog.space, &t2);
    drop(permit);
    assert_eq!(catalog.code.arena.read_branch_target(s1), t1.native_entry());
    assert_eq!(catalog.code.arena.read_branch_target(s2), t2.native_entry());

    catalog.code.unadmit(0x2000..0x3000);
    assert_eq!(catalog.code.arena.read_branch_target(s1), v1);
    assert_eq!(catalog.code.arena.read_branch_target(s2), v2);
}

#[test]
#[should_panic(expected = "exceeds ARM64 B reach")]
fn arena_budget_exceeding_arm64_branch_reach_panics() {
    let _ = Arena::new(128 * 1024 * 1024 + 4096);
}

#[test]
fn admission_publishes_the_entry_and_revocation_clears_only_its_own_slot() {
    let mut catalog = Catalog::new();
    let first = catalog.publish(0x1000, 0xd503_201f);
    assert_eq!(catalog.slot(0x1000), 0, "publication alone does not admit");
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &first);
    assert_eq!(catalog.slot(0x1000), first.native_entry());
    assert_eq!(first.native_entry(), first.code_address());
    assert!(catalog.code.is_admitted(&first));
    drop(permit);

    let second = catalog.publish(0x2000, 0x9100_0400);
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &second);
    assert_eq!(catalog.slot(0x2000), second.native_entry());
    assert_eq!(catalog.slot(0x1000), first.native_entry());
    drop(permit);

    // 字节未变的 IC 不撤销；改变后撤销只清自己的项，旧产物留到排空。
    catalog.code.retire_changed(&catalog.space, 0x1000..0x1004);
    assert_eq!(catalog.slot(0x1000), first.native_entry());
    segments::words(&catalog.space, 0x1000, &[0x9100_0800]);
    assert!(unsafe { catalog.code.validate(&catalog.space, 0x1000, Isa::A64) }.is_none());
    assert_eq!(catalog.slot(0x1000), 0);
    assert!(!catalog.code.is_admitted(&first));
    assert!(catalog.code.get(0x1000, Isa::A64).is_none());
    assert_eq!(catalog.slot(0x2000), second.native_entry());

    // 撤下准入只清表项，产物留在目录中等待重验。
    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(catalog.slot(0x2000), 0);
    assert!(Arc::ptr_eq(
        &second,
        &catalog.code.get(0x2000, Isa::A64).unwrap()
    ));
}

#[test]
fn exclusive_artifacts_do_not_enter_the_jump_table() {
    let mut catalog = Catalog::new();
    let words = [0x885f_fc03u32, 0x8804_fc02, 0xd65f_03c0];
    segments::words(&catalog.space, 0x1000, &words);
    let source = Source::new(
        Isa::A64,
        0x1000,
        catalog.space.read_code(0x1000, 12).unwrap(),
    )
    .unwrap();
    let executable = catalog
        .code
        .publish(Block::linear(source, A64Features::new(false, false)).unwrap())
        .unwrap();
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &executable);
    assert_eq!(executable.native_entry(), 0);
    assert_eq!(catalog.slot(0x1000), 0);
    assert!(!catalog.code.is_admitted(&executable));
    drop(permit);
}

#[test]
fn execution_return_admits_interwork_bridge_return_directly_unless_dit() {
    use crate::execution::ExecutionBinding;
    use asl_abi_shim::{EXECUTION_ISA_X64, EXECUTION_RETURN, ExecutionConfig};

    let (image, ret_pc) = (0x2000u64, 0x2000u64 + EXECUTION_RETURN as u64);
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        ..ExecutionConfig::default()
    };
    let binding = ExecutionBinding::at(image, EXECUTION_RETURN as u64, &config).unwrap();
    let branch_site =
        |code: &Code, index: usize| match code.arena.exit_slots_for(Isa::A64, ret_pc)[index] {
            LinkSite::Branch { offset, vacant } => (offset, vacant),
            other => panic!("expected Branch exit slot, got {other:?}"),
        };

    // 1. 非 DIT：EXECUTION_RETURN 准入后在 JumpTables 指向 shim_interwork_bridge_return，
    //    且指向它的同 ISA 分支出口槽因超出 Arena ±128 MiB 范围而安全保持离场桩（不 panic）。
    let mut catalog = Catalog::new();
    let _brancher = catalog.publish(0x1000, 0x1400_0401); // B 0x2004
    let (branch_slot, branch_vacant) = branch_site(&catalog.code, 0);
    let ret_source = Source::for_execution_entry(ret_pc, binding).unwrap();
    let ret_exec = catalog
        .code
        .publish(Block::linear(ret_source, A64Features::new(false, false)).unwrap())
        .unwrap();
    let permit = catalog.control.enter().unwrap().unwrap();
    catalog.code.admit_native(&ret_exec).unwrap();
    let direct = crate::runtime::asm::interwork_bridge_return();
    assert_eq!(catalog.slot(ret_pc), direct);
    assert!(catalog.code.is_admitted(&ret_exec));
    assert_eq!(
        catalog.code.arena.read_branch_target(branch_slot),
        branch_vacant
    );
    drop(permit);

    // 发布在准入之后的调用方同样安全保持离场桩；unadmit 与 revoke 均精准清零 JumpTables。
    let _late = catalog.publish(0x1008, 0x1400_03ff); // B 0x2004
    let (late_slot, late_vacant) = branch_site(&catalog.code, 1);
    assert_eq!(
        catalog.code.arena.read_branch_target(late_slot),
        late_vacant
    );
    catalog.code.unadmit(ret_pc..ret_pc + 4);
    assert_eq!(
        (catalog.slot(ret_pc), catalog.code.is_admitted(&ret_exec)),
        (0, false)
    );
    catalog.code.admit_native(&ret_exec).unwrap();
    catalog.code.revoke(ret_pc, Isa::A64);
    assert_eq!(catalog.slot(ret_pc), 0);

    // 2. DIT 模式：保持常规产物入口，不直跳 shim_interwork_bridge_return。
    let dit_features = A64Features::new(true, false);
    let dit_target = Target::new(dit_features, dit_features).unwrap();
    assert_eq!(
        Code::admit_entry_for(dit_target, &ret_exec),
        ret_exec.native_entry()
    );
    assert_ne!(Code::admit_entry_for(dit_target, &ret_exec), direct);
    if Arena::host_features().dit() {
        let mut dit_code = Code::new(dit_target, Code::ARENA_BYTES, None).unwrap();
        let dit_exec = dit_code
            .publish(
                Block::linear(
                    Source::for_execution_entry(ret_pc, binding).unwrap(),
                    dit_features,
                )
                .unwrap(),
            )
            .unwrap();
        dit_code.admit_native(&dit_exec).unwrap();
        assert_eq!(
            dit_code.tables().get(Isa::A64, ret_pc),
            dit_exec.native_entry()
        );
        assert!(dit_code.is_admitted(&dit_exec));
    }
}
