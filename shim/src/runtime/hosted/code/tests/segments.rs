use super::*;
use crate::runtime::{RunControl, files::Table, memory::AddressSpace};

const PAGE: u64 = 4096;
const RWX: i32 = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
const LOAD: u32 = 0x885f_fc03;
const STORE: u32 = 0x8804_fc02;
const RET: u32 = 0xd65f_03c0;

pub(super) fn space(pages: &[u64]) -> AddressSpace {
    let mut space = AddressSpace::new(
        6 * PAGE as usize,
        1 << 47..(1 << 47) + 2 * PAGE,
        Arc::new(Table::default()),
    )
    .unwrap();
    for &page in pages {
        map(&mut space, page);
    }
    space
}

fn map(space: &mut AddressSpace, page: u64) {
    unsafe {
        space.map([
            page,
            PAGE,
            RWX as u64,
            (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
            0,
            0,
        ])
    }
    .unwrap();
}

pub(super) fn words(space: &AddressSpace, pc: u64, words: &[u32]) {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    // 调用方已经在这些 guest 页建立真实可写映射，不跨映射编辑保留引用。
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (space.window_base().unwrap() + pc) as *mut u8,
            bytes.len(),
        );
    }
}

#[test]
fn executable_fragments_across_an_unmapped_page_are_independent_dependencies() {
    let _execution = source_thread();
    let control = RunControl::default();
    let space = space(&[0x1000, 0x3000]);
    words(&space, 0x1000, &[LOAD, 0x1400_07ff]);
    words(&space, 0x3000, &[STORE, RET]);
    let input = Source::from_segments(
        Isa::A64,
        vec![
            (0x1000, space.read_code(0x1000, 8).unwrap().into()),
            (0x3000, space.read_code(0x3000, 8).unwrap().into()),
        ],
    )
    .unwrap();
    let features = A64Features::new(false, false);
    let crate::frontend::Scan::Complete(block) = Block::scan(0x1000, input, features).unwrap()
    else {
        panic!("both executable fragments are available");
    };
    let mut code = Code::new_test(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        test_data_dir(),
    )
    .unwrap();
    let executable = code.publish(block).unwrap();
    assert!(unsafe { Code::runnable(&space, &executable) });
    assert!(code.changed(&space, 0x2000..0x2004).is_empty());
    words(&space, 0x3000, &[0xd503_201f]);
    assert!(!unsafe { Code::runnable(&space, &executable) });
    assert_eq!(code.changed(&space, 0x3000..0x3004), [(0x1000, Isa::A64)]);
    let pause = control.suspend(|| Ok(())).unwrap();
    unsafe { code.validate(&space, 0x1000, Isa::A64) };
    assert!(code.get(0x1000, Isa::A64).is_none());
    pause.resume().unwrap();
}

#[test]
fn skipped_literal_data_does_not_refresh_or_consume_another_publication() {
    let _execution = source_thread();
    let control = RunControl::default();
    let mut space = space(&[0x1000]);
    words(&space, 0x1000, &[LOAD, 0x1400_0004, 1, 2, 3, STORE, RET]);
    let features = A64Features::new(false, false);
    let input = Source::new(Isa::A64, 0x1000, space.read_code(0x1000, 28).unwrap()).unwrap();
    let crate::frontend::Scan::Complete(block) = Block::scan(0x1000, input, features).unwrap()
    else {
        panic!()
    };
    let mut code = Code::new_test(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        test_data_dir(),
    )
    .unwrap();
    let executable = code.publish(block).unwrap();
    let remaining = code.arena.remaining();
    for value in 4..8 {
        words(&space, 0x1008, &[value]);
        assert!(unsafe { Code::runnable(&space, &executable) });
        assert!(code.changed(&space, 0x1008..0x100c).is_empty());
        let pause = control.suspend(|| Ok(())).unwrap();
        unsafe { code.validate(&space, 0x1000, Isa::A64) };
        pause.resume().unwrap();
        assert!(Arc::ptr_eq(
            &executable,
            &code.get(0x1000, Isa::A64).unwrap()
        ));
        assert_eq!(code.arena.remaining(), remaining);
    }
    // IC 核字节允许真实 RW 阶段；执行入场仍必须检查 EXEC。
    unsafe { space.protect(0x1000, PAGE, libc::PROT_READ | libc::PROT_WRITE) }.unwrap();
    assert!(code.changed(&space, 0x1000..0x1004).is_empty());
    assert!(!unsafe { Code::runnable(&space, &executable) });
    words(&space, 0x1000, &[0xd503_201f]);
    assert_eq!(code.changed(&space, 0x1000..0x1004), [(0x1000, Isa::A64)]);
}

#[test]
fn a_newly_mapped_deferred_page_invalidates_only_the_partial_entry() {
    let _execution = source_thread();
    let control = RunControl::default();
    let mut space = space(&[0x1000]);
    words(&space, 0x1ffc, &[LOAD]);
    let features = A64Features::new(false, false);
    let input = Source::new(Isa::A64, 0x1ffc, LOAD.to_le_bytes().as_slice()).unwrap();
    let block = Block::partial(0x1ffc, input, features).unwrap();
    let mut code = Code::new_test(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        test_data_dir(),
    )
    .unwrap();
    let executable = code.publish(block).unwrap();
    assert!(unsafe { Code::runnable(&space, &executable) });
    let pause = control.suspend(|| Ok(())).unwrap();
    map(&mut space, 0x2000);
    words(&space, 0x2000, &[STORE, RET]);
    assert!(!unsafe { Code::runnable(&space, &executable) });
    unsafe { code.validate(&space, 0x1ffc, Isa::A64) };
    assert!(code.get(0x1ffc, Isa::A64).is_none());
    pause.resume().unwrap();
}
