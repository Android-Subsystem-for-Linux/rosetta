//! `SHC3` 多 `Target` `CachePool` 隔离、上限退化、并发访问与 `tso_unaligned_pcs` 接缝验证。
use super::*;
use crate::runtime::cache::MAX_ACTIVE_TARGETS;
use std::sync::Barrier;

#[test]
fn cache_pool_isolates_targets_respects_cap_and_handles_concurrent_access() {
    let features = A64Features::new(false, false);
    let base = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let directory = crate::runtime::cache::tests::Directory::new();
    let pool = Arc::new(CachePool::new(base, directory.path()).unwrap());
    let x64_bytes: &[u8] = &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xc3];
    let source = Source::new(Isa::X64, 0x1000, x64_bytes).unwrap();

    // 1. 4 个活跃 Target（含 base）各自隔离落盘并独立命中。
    let active = [
        base,
        base.with_x64_tso(X64TsoMode::StoreRelease),
        base.with_x64_tso(X64TsoMode::ScalarTso),
        base.with_x64_cpu_features(EXECUTION_CPU_DISABLE_AVX),
    ];
    assert_eq!(active.len(), MAX_ACTIVE_TARGETS);
    for (idx, target) in active.into_iter().enumerate() {
        let cache = pool.cache_for(target).expect("within MAX_ACTIVE_TARGETS");
        let artifact = Compiler::compile(source.clone(), target)
            .unwrap()
            .with_trap(idx * 4);
        cache.store_artifact(artifact);
    }
    pool.flush_all();
    assert_eq!(pool.active_targets(), MAX_ACTIVE_TARGETS);
    for target in active {
        assert_eq!(pool.len_for(target), 1);
    }

    // 2. 第 5 个不同 Target 超过上限时优雅返回 None，绝不淘汰已有活跃 Target。
    let overflow = base.with_x64_tso(X64TsoMode::Full);
    assert!(pool.cache_for(overflow).is_none());
    assert_eq!(pool.active_targets(), MAX_ACTIVE_TARGETS);
    assert_eq!(pool.len_for(overflow), 0);

    // 3. 多线程并发竞争懒初始化与上限裁剪：无死锁、同一 Target 返回同一 Arc<Cache> 且不超上限。
    let concurrent_dir = crate::runtime::cache::tests::Directory::new();
    let concurrent_pool = Arc::new(CachePool::new(base, concurrent_dir.path()).unwrap());
    let targets = [
        base.with_x64_tso(X64TsoMode::StoreRelease),
        base.with_x64_tso(X64TsoMode::ScalarTso),
        base.with_x64_tso(X64TsoMode::Full),
        base.with_x64_fast_nan(false),
        base.with_x64_cpu_features(EXECUTION_CPU_DISABLE_AVX),
    ];
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for worker in 0..8usize {
        let pool = Arc::clone(&concurrent_pool);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut seen = Vec::new();
            for step in 0..targets.len() {
                let target = targets[(worker + step) % targets.len()];
                if let Some(cache) = pool.cache_for(target) {
                    seen.push((target, Arc::as_ptr(&cache) as usize));
                }
            }
            seen
        }));
    }
    let mut canonical: HashMap<Target, usize> = HashMap::new();
    for handle in handles {
        for (target, ptr) in handle.join().unwrap() {
            let entry = canonical.entry(target).or_insert(ptr);
            assert_eq!(*entry, ptr, "concurrent cache_for returned distinct Arc");
        }
    }
    assert_eq!(concurrent_pool.active_targets(), MAX_ACTIVE_TARGETS);
    assert_eq!(canonical.len(), MAX_ACTIVE_TARGETS - 1);
}

#[test]
fn tso_unaligned_pcs_seam_bypasses_persistent_cache_and_clears_on_release() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let mut code = Code::new(target, Code::ARENA_BYTES, None).unwrap();
    let source = Source::new(Isa::X64, 0x2000, [0x90u8; 8].as_slice()).unwrap();

    assert!(!code.is_tso_unaligned(0x2004));
    assert!(!code.has_tso_unaligned_in_page(0x2000));
    assert!(code.tso_unaligned_plan(&source).is_none());
    assert!(code.persistent(&source, target));

    code.tso_unaligned_pcs.insert(0x2004);
    assert!(code.is_tso_unaligned(0x2004));
    assert!(code.has_tso_unaligned_in_page(0x2000));
    assert!(!code.has_tso_unaligned_in_page(0x3000));
    assert_eq!(
        code.tso_unaligned_plan(&source),
        Some(BTreeSet::from([0x2004]))
    );
    assert!(!code.persistent(&source, target));

    // flush 保留，release_address_space 清空。
    // SAFETY: 测试独占 Code，无运行中的执行线程。
    unsafe { code.flush() }.unwrap();
    assert!(code.is_tso_unaligned(0x2004));
    // SAFETY: 测试独占 Code，无运行中的执行线程。
    unsafe { code.release_address_space() }.unwrap();
    assert!(!code.is_tso_unaligned(0x2004));
    assert!(!code.has_tso_unaligned_in_page(0x2000));
    assert!(code.tso_unaligned_plan(&source).is_none());
}
