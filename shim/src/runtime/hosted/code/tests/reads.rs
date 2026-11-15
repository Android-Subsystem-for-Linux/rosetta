//! 折叠了 guest 数据的产物按数据页找到：写故障与映射编辑撤下准入，Sentry 写入按字节核对。
use super::*;
use crate::{
    runtime::{RunControl, files::Table, memory::AddressSpace},
    source::Reads,
};

const PAGE: u64 = 4096;
const ENTRY: u64 = 0x1000;
/// 离入口超过一个跨度预算，只能经数据页的登记找到。
const SLOT: u64 = 0x9000;

fn write(space: &AddressSpace, address: u64, bytes: &[u8]) {
    // 调用方已经在这些 guest 页建立真实可写映射，不跨映射编辑保留引用。
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (space.window_base().unwrap() + address) as *mut u8,
            bytes.len(),
        );
    }
}

#[test]
fn folded_data_pages_find_their_readers() {
    let _execution = source_thread();
    let control = RunControl::default();
    let mut space = AddressSpace::new(
        16 * PAGE as usize,
        1 << 47..(1 << 47) + 2 * PAGE,
        Arc::new(Table::default()),
    )
    .unwrap();
    for page in [ENTRY, SLOT] {
        let protection = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        let flags = libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        unsafe { space.map([page, PAGE, protection as u64, flags as u64, 0, 0]) }.unwrap();
    }
    // JMP [RIP+0x7ffa]：目标槽在 SLOT。
    write(&space, ENTRY, &[0xff, 0x25, 0xfa, 0x7f, 0, 0]);
    write(&space, SLOT, &0x2000u64.to_le_bytes());
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let mut code = Code::new_test(target, Code::ARENA_BYTES, test_data_dir()).unwrap();
    let source = Source::new(Isa::X64, ENTRY, space.read_code(ENTRY, 6).unwrap()).unwrap();
    let crate::frontend::Scan::Complete(block) = Block::scan(ENTRY, source, features).unwrap()
    else {
        panic!("the jump is complete");
    };
    let slot = space.read_source_bytes(SLOT, 8).unwrap().into();
    let reads = Reads::new(vec![(SLOT, slot)], None).unwrap();
    let executable = code.publish(block.with_reads(reads)).unwrap();
    assert!(
        executable
            .artifact()
            .exit_slots()
            .iter()
            .any(|slot| slot.pc == 0x2000)
    );
    let admit = |code: &mut Code, space: &AddressSpace| {
        let _permit = control.enter().unwrap().unwrap();
        assert!(unsafe { Code::runnable(space, &executable) });
        code.admit_native(&executable).unwrap();
    };
    admit(&mut code, &space);
    assert!(Code::depends_on(&executable, SLOT + 7..SLOT + 8));
    assert!(!Code::depends_on(&executable, SLOT + 8..SLOT + PAGE));

    // 写故障与映射编辑：只撤下读取这一页的产物。
    code.unadmit(SLOT + PAGE..SLOT + 2 * PAGE);
    assert!(code.is_admitted(&executable));
    code.unadmit(SLOT..SLOT + PAGE);
    assert!(!code.is_admitted(&executable));
    admit(&mut code, &space);

    // Sentry 写入：读到的字节未变时保留准入，变了才撤下。
    code.unadmit_written(&space, SLOT..SLOT + PAGE);
    assert!(code.is_admitted(&executable));
    write(&space, SLOT, &0x3000u64.to_le_bytes());
    code.unadmit_written(&space, SLOT..SLOT + PAGE);
    assert!(!code.is_admitted(&executable));
    let permit = control.enter().unwrap().unwrap();
    assert!(!unsafe { Code::runnable(&space, &executable) });
    drop(permit);
}
