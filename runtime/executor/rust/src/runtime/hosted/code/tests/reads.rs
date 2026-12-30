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
    // SAFETY: 调用方已经在这些 guest 页建立真实可写映射，不跨映射编辑保留引用。
    unsafe { space.write_guest_bytes(address, bytes) };
}

#[test]
fn folded_data_pages_find_their_readers() {
    let _execution = source_thread();
    let control = RunControl::default();
    let mut space = AddressSpace::new(
        16 * PAGE as usize,
        1 << 47..(1 << 47) + 4 * PAGE,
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
    let mut code = Code::new(target, Code::ARENA_BYTES, None).unwrap();
    let source = Source::new(Isa::X64, ENTRY, space.read_code(ENTRY, 6).unwrap()).unwrap();
    let crate::frontend::Scan::Complete(block) = Block::scan(ENTRY, source, features).unwrap()
    else {
        panic!("the jump is complete");
    };
    let slot = space.read_source_bytes(SLOT, 8).unwrap().into();
    let reads = Reads::new(vec![(SLOT, slot)], None).unwrap();
    let executable = code.publish(block.with_reads(reads)).unwrap();
    assert!(!code.arena.exit_slots_for(Isa::X64, 0x2000).is_empty());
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

#[test]
fn deopt_lifecycle_bypasses_persistent_cache_and_survives_flush_until_release() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut code =
        Code::new_with_subpage(target, Code::ARENA_BYTES, directory.path(), true).unwrap();

    // 9 条 A64 指令块（达到持久缓存最小条数阈值）：含一条 `LDR X0, [X1]` 位于 0x1004。
    let mut words = vec![0xd503_201fu32; 9];
    words[1] = 0xf940_0020; // LDR X0, [X1] @ 0x1004
    words[8] = 0xd65f_03c0; // RET
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let direct = code
        .publish(Block::linear(source.clone(), features).unwrap())
        .unwrap();
    assert!(!direct.has_soft_mmu());
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), 1);

    // 普通命中前 DEOPT_THRESHOLD - 1 次不触发去优化，第 DEOPT_THRESHOLD 次触发；
    // 独占块 immediate=true 首击即触发。
    for _ in 0..Code::DEOPT_THRESHOLD - 1 {
        assert!(!code.record_mixed_hit(0x1004, false));
        assert!(!code.is_deopted(0x1004));
    }
    assert!(code.record_mixed_hit(0x1004, false));
    assert!(code.is_deopted(0x1004));
    assert!(code.has_deopt_in_page(0x1000));
    assert!(code.record_mixed_hit(0x2008, true));
    assert!(code.is_deopted(0x2008));

    // 去优化撤销不污染 rewritten，并按 block_id/覆盖区间精准撤销旧 Direct 产物。
    code.revoke_for_deopt(0x1000, Isa::A64, direct.id(), &[0x1004])
        .unwrap();
    assert!(code.get(0x1000, Isa::A64).is_none());
    assert!(!code.rewritten_page(0x1000));
    assert!(!code.persistent(&source, target));

    let plan = code
        .soft_mmu_plan(&source)
        .expect("deopt_pcs must yield a SoftMmuPlan");
    assert!(plan.deopt_pcs.contains(&0x1004));
    assert!(plan.allow_fast_slow_split);
    assert!(plan.allow_sp_cache);
    let prepared = code
        .translator
        .translate_with_mode(
            Block::linear(source.clone(), features).unwrap(),
            target,
            false,
            SoftMmuMode::Deopt(&plan),
            None,
        )
        .unwrap();
    let deopted = code.publish_prepared(prepared).unwrap();
    assert!(deopted.has_soft_mmu());

    // flush 保留 deopt_pcs，release_address_space 清空 deopt_pcs。
    unsafe { code.flush() }.unwrap();
    assert!(code.is_deopted(0x1004));
    assert!(code.has_deopt_in_page(0x1000));
    unsafe { code.release_address_space() }.unwrap();
    assert!(!code.is_deopted(0x1004));
    assert!(!code.has_deopt_in_page(0x1000));
    assert!(code.soft_mmu_plan(&source).is_none());
}

#[test]
fn persistent_cache_reload_preserves_has_a64_exclusive_flag() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let directory = crate::runtime::cache::tests::Directory::new();

    // 闭合 A64 独占块（5 条指令 >= MIN_INSTRUCTIONS）：ldaxr/cmp/b.ne/stlxr/ret。
    let words: [u32; 5] = [
        0x885f_fc40, // ldaxr w0, [x2]
        0x6b01_001f, // cmp w0, w1
        0x5400_0041, // b.ne +8
        0x8803_fc44, // stlxr w3, w4, [x2]
        0xd65f_03c0, // ret
    ];
    let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes.clone()).unwrap();

    // 第一次编译并落盘至 SHC3 持久缓存。
    {
        let mut writer =
            Code::new_with_subpage(target, Code::ARENA_BYTES, directory.path(), true).unwrap();
        let published = writer
            .publish(Block::linear(source.clone(), features).unwrap())
            .unwrap();
        assert!(published.has_a64_exclusive());
        assert!(!published.has_soft_mmu());
        writer.translator.pool.flush_all();
        assert_eq!(writer.translator.pool.len_for(target), 1);
    }

    // 第二个全新 Code 实例分别通过快路径（try_fast_cached）与常规译码路径命中 SHC3 缓存，
    // 经 `Arena::publish_materialized` 发布的产物必须保留 `has_a64_exclusive() == true`。
    let mut reader =
        Code::new_with_subpage(target, Code::ARENA_BYTES, directory.path(), true).unwrap();
    let fast_key = crate::runtime::cache::Cache::fast_key(Isa::A64, 0x1000, &bytes[..16]);
    let fast = reader
        .translator
        .try_fast_cached(target, Isa::A64, 0x1000, fast_key, |segments| {
            assert_eq!(segments, &[(0, bytes.len() as u32)]);
            Some(source.clone())
        })
        .expect("SHC3 fast cache hit for Direct A64 exclusive block");
    let reloaded_fast = reader.publish_prepared(fast).unwrap();
    assert!(
        reloaded_fast.has_a64_exclusive(),
        "SHC3 fast-path reload must preserve has_a64_exclusive"
    );
    assert!(!reloaded_fast.has_soft_mmu());

    // 不同页重基址命中 SHC3（ASLR 4 KiB 平移）同样必须保留 `has_a64_exclusive`。
    let rebased = Source::new(Isa::A64, 0x5000, bytes).unwrap();
    let reloaded_rebased = reader
        .publish(Block::linear(rebased, features).unwrap())
        .unwrap();
    assert!(
        reloaded_rebased.has_a64_exclusive(),
        "SHC3 rebased reload must preserve has_a64_exclusive"
    );
    assert!(!reloaded_rebased.has_soft_mmu());
}
