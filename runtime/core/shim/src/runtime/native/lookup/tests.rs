use super::*;

#[test]
fn return_cache_is_aligned_and_tracks_forget_invalidate_bases_and_clear() {
    let cache = LookupCache::register().unwrap();
    let (_, base) = cache.bases(77).unwrap();
    assert_eq!(base % 64, 0, "return cache must be 64-byte aligned");

    let pc_a = 0x0040_1234u64;
    let pc_b = 0x0040_1255u64;
    let idx_a = ReturnCache::index(pc_a);
    let idx_b = ReturnCache::index(pc_b);
    assert_ne!(idx_a, idx_b);

    // 模拟 interwork.S 写回 (!pc, entry)。
    let write_slot = |pc: u64, entry: u64| {
        let index = ReturnCache::index(pc);
        cache.return_cache.0[index * 2 + 1].store(entry, Ordering::Relaxed);
        cache.return_cache.pc(index).store(!pc, Ordering::Relaxed);
    };
    let read_tag = |pc: u64| {
        let index = ReturnCache::index(pc);
        cache.return_cache.pc(index).load(Ordering::Relaxed)
    };

    write_slot(pc_a, 0xaaaa_1000);
    write_slot(pc_b, 0xbbbb_2000);
    assert_eq!(read_tag(pc_a), !pc_a);
    assert_eq!(read_tag(pc_b), !pc_b);

    // A64 的 forget 不得清掉 x64 返回缓存槽。
    LookupCache::forget(Isa::A64, pc_a);
    assert_eq!(read_tag(pc_a), !pc_a);

    // X64 的 forget 仅精准清零对应返回缓存槽为 0，不影响其他槽。
    LookupCache::forget(Isa::X64, pc_a);
    assert_eq!(read_tag(pc_a), 0);
    assert_eq!(read_tag(pc_b), !pc_b);

    // invalidate 清零全部返回缓存槽。
    write_slot(pc_a, 0xaaaa_1000);
    cache.invalidate().unwrap();
    assert_eq!(read_tag(pc_a), 0);
    assert_eq!(read_tag(pc_b), 0);

    // clear(tables) 仅清空绑定同一 tables 的返回缓存。
    write_slot(pc_a, 0xaaaa_1000);
    // SAFETY: 测试独占该 tables id，没有执行线程正在读取本缓存。
    unsafe { LookupCache::clear(78) }.unwrap();
    assert_eq!(read_tag(pc_a), !pc_a);
    // SAFETY: 同上。
    unsafe { LookupCache::clear(77) }.unwrap();
    assert_eq!(read_tag(pc_a), 0);

    // bases() 切换 tables 时整体清零返回缓存；同表重复调用保留内容。
    write_slot(pc_a, 0xaaaa_1000);
    let (_, same_base) = cache.bases(77).unwrap();
    assert_eq!(same_base, base);
    assert_eq!(read_tag(pc_a), !pc_a);
    let (_, next_base) = cache.bases(79).unwrap();
    assert_eq!(next_base, base);
    assert_eq!(read_tag(pc_a), 0);

    // empty() 返回 64 字节对齐且全零的静态返回缓存。
    let (_, empty_base) = LookupCache::empty();
    assert_eq!(empty_base % 64, 0);
    // SAFETY: empty_base 指向进程生命周期内只读全零的静态 ReturnCache。
    let words = unsafe { std::slice::from_raw_parts(empty_base as *const u64, RETURN_ENTRIES * 2) };
    assert!(words.iter().all(|&word| word == 0));
}
