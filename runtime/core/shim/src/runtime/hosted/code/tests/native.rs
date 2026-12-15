use super::*;
use crate::runtime::{RunControl, memory::AddressSpace};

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
    let (early_slot, early_vacant) = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[0];
    let target = catalog.publish(0x2000, 0xd503_201f);
    assert_eq!(catalog.code.arena.read_slot(early_slot), early_vacant);
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(
        catalog.code.arena.read_slot(early_slot),
        target.native_entry()
    );
    drop(permit);
    // 目标准入之后发布的调用方在发布时就读到入口。
    let _late = catalog.publish(0x1008, 0x1400_03fe);
    let (late_slot, late_vacant) = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[1];
    assert_eq!(
        catalog.code.arena.read_slot(late_slot),
        target.native_entry()
    );

    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(
        (
            catalog.code.arena.read_slot(early_slot),
            catalog.code.arena.read_slot(late_slot)
        ),
        (early_vacant, late_vacant)
    );
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(
        catalog.code.arena.read_slot(late_slot),
        target.native_entry()
    );
    drop(permit);

    // 来源改变后撤销；指向别的产物的槽不受影响。
    segments::words(&catalog.space, 0x2000, &[0x9100_0800]);
    assert!(unsafe { catalog.code.validate(&catalog.space, 0x2000, Isa::A64) }.is_none());
    assert_eq!(
        (
            catalog.code.arena.read_slot(early_slot),
            catalog.code.arena.read_slot(late_slot)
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
    let (slot, vacant) = catalog.code.arena.exit_slots_for(Isa::A64, 0x2000)[0];
    assert_eq!(vacant, 0);
    assert_eq!(catalog.code.arena.read_slot(slot), 0);

    let target = catalog.publish(0x2000, 0xd65f_03c0);
    let permit = catalog.control.enter().unwrap().unwrap();
    Catalog::admit(&mut catalog.code, &catalog.space, &target);
    assert_eq!(catalog.code.arena.read_slot(slot), target.native_entry());
    drop(permit);

    catalog.code.unadmit(0x2000..0x2004);
    assert_eq!(catalog.code.arena.read_slot(slot), 0);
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
