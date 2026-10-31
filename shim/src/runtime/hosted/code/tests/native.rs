use super::*;
use crate::runtime::{NativeCache, RunControl, memory::AddressSpace, native::NativeEntry};
use std::sync::atomic::{AtomicPtr, Ordering};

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
            code: Code::new_test(
                Target::new(features, features).unwrap(),
                Code::ARENA_BYTES,
                test_data_dir(),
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

    fn admit(&self, executable: &Arc<Executable>) {
        assert!(unsafe { Code::runnable(&self.space, executable) });
        self.code.admit_native(executable);
    }

    fn slot(&self, pc: u64) -> *mut NativeEntry {
        let cache = self.code.native_cache();
        let index = NativeCache::slot(pc);
        // 按固定 dispatcher 使用的真实 ABI 读取原子槽，不增加测试生产入口。
        let slots = unsafe {
            (Arc::as_ptr(&cache).cast::<u8>().add(NativeCache::SLOTS))
                .cast::<AtomicPtr<NativeEntry>>()
        };
        unsafe { &*slots.add(index) }.load(Ordering::Acquire)
    }
}

#[test]
fn verified_collision_keeps_owners_and_publication_epoch_is_not_admission_count() {
    let mut catalog = Catalog::new();
    let cache = catalog.code.native_cache();
    assert_eq!(cache.publication_epoch(), 1); // 唯一 bootstrap LDR publication。
    let first = catalog.publish(0x1000, 0xd503_201f);
    assert_eq!(cache.publication_epoch(), 2);
    assert!(catalog.slot(0x1000).is_null());
    let permit = catalog.control.enter().unwrap().unwrap();
    catalog.admit(&first);
    let header = catalog.slot(0x1000);
    assert_eq!(header, first.native_entry());
    let source = &first.artifact().source().segments()[0];
    let view = unsafe { &*header };
    assert_eq!(view.guest_pc, 0x1000);
    assert_eq!(view.count, 1);
    assert_eq!(view.segments, first._native_segments.as_ptr());
    assert_eq!(unsafe { (*view.segments).start }, source.start());
    assert_eq!(
        unsafe { (*view.segments).expected },
        source.bytes().as_ptr()
    );
    assert_eq!(unsafe { (*view.segments).length }, 4);
    assert_eq!(
        view.chain_pc,
        first.mapping.execute.as_ptr() as u64
            + first.offset as u64
            + u64::from(first.artifact().chain_offset().unwrap())
    );
    let owner = unsafe { header.cast::<u8>().sub(Executable::NATIVE_OFFSET) }.cast::<Executable>();
    assert_eq!(owner, Arc::as_ptr(&first).cast_mut());
    drop(permit);

    let second = catalog.publish(0x2000, 0x9100_0400);
    assert_eq!(cache.publication_epoch(), 3);
    let permit = catalog.control.enter().unwrap().unwrap();
    catalog.admit(&second); // 两个不同完整 tag 恰好落同一槽。
    assert_eq!(catalog.slot(0x1000), second.native_entry());
    assert!(Arc::ptr_eq(
        &first,
        &catalog.code.get(0x1000, Isa::A64).unwrap()
    ));
    assert_eq!(unsafe { (*header).guest_pc }, 0x1000);
    catalog.admit(&first);
    assert_eq!(catalog.slot(0x1000), first.native_entry());
    assert_eq!(cache.publication_epoch(), 3);
    drop(permit);

    let pause = catalog.control.suspend(|| Ok(())).unwrap();
    catalog.code.retire_changed(&catalog.space, 0x1000..0x1004);
    assert_eq!(catalog.slot(0x1000), first.native_entry()); // unchanged IC。
    segments::words(&catalog.space, 0x1000, &[0x9100_0800]);
    unsafe { catalog.code.validate(&catalog.space, 0x1000, Isa::A64) };
    assert!(catalog.slot(0x2000).is_null());
    assert!(catalog.code.get(0x1000, Isa::A64).is_none());
    assert!(Arc::ptr_eq(
        &second,
        &catalog.code.get(0x2000, Isa::A64).unwrap()
    ));
    assert_eq!(cache.publication_epoch(), 3);
    pause.resume().unwrap();
    assert_eq!(source.bytes(), 0xd503_201fu32.to_le_bytes());

    let permit = catalog.control.enter().unwrap().unwrap();
    catalog.admit(&second);
    drop(permit);
    let pause = catalog.control.suspend(|| Ok(())).unwrap();
    segments::words(&catalog.space, 0x2000, &[0xd503_201f]);
    catalog.code.retire_changed(&catalog.space, 0x2000..0x2004);
    assert!(catalog.slot(0x2000).is_null());
    assert!(catalog.code.get(0x2000, Isa::A64).is_none());
    assert_eq!(cache.publication_epoch(), 3);
    pause.resume().unwrap();
}

#[test]
fn exclusive_artifacts_do_not_enter_the_native_directory() {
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
    catalog.admit(&executable);
    assert!(catalog.slot(0x1000).is_null());
    assert!(executable._native_segments.is_empty());
    drop(permit);
}
