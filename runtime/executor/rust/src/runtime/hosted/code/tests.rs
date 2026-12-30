mod cache_pool;
mod deopt;
mod native;
pub(in crate::runtime) mod observation;
mod reads;
mod segments;
mod tso;
mod unsupported;

use super::*;
use crate::target::{A64Features, X64AddressWidth, X64TsoMode};
use asl_abi_shim::{EXECUTION_CPU_DISABLE_AVX, EXECUTION_ISA_X64, ExecutionConfig};

impl Code {
    /// 生产路径在锁外准备、锁内发布；测试在同一处按当前编译条件完成两步。
    fn publish(&mut self, block: Block) -> io::Result<Arc<Executable>> {
        if let Some(code) = self.published(block.entry(), block.source(), block.deferred())? {
            return Ok(code);
        }
        let target = self.target_for(block.source().isa());
        let persistent = self.persistent(block.source(), target);
        let prepared = self
            .translator
            .translate(block, target, persistent)
            .map_err(TranslateError::into_io)?;
        self.publish_prepared(prepared)
    }
}

fn source_thread() -> crate::runtime::ExecutionThread {
    let mut mask = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) },
        0
    );
    for signal in [libc::SIGSEGV, libc::SIGBUS] {
        assert_eq!(unsafe { libc::sigismember(&mask, signal) }, 0);
    }
    crate::runtime::ExecutionThread::new().unwrap()
}

#[test]
fn reuse_requires_the_actual_source_bytes_and_pc() {
    let _execution = source_thread();
    let space = segments::space(&[0x1000, 0x2000]);
    segments::words(&space, 0x1ffc, &[0xd503_201f, 0xd503_201f]);
    let control = crate::runtime::RunControl::default();
    let features = A64Features::new(false, false);
    let mut code = Code::new(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        None,
    )
    .unwrap();
    let nop = 0xd503_201fu32.to_le_bytes();
    let source = Source::new(Isa::A64, 0x1ffc, nop.as_slice()).unwrap();
    let original = code
        .publish(Block::linear(source.clone(), features).unwrap())
        .unwrap();
    assert!(Arc::ptr_eq(
        &original,
        &code
            .publish(Block::linear(source, features).unwrap())
            .unwrap()
    ));
    let elsewhere = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x2000, nop.as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &elsewhere));
    let add = 0x9100_0400u32.to_le_bytes();
    let remaining = code.arena.remaining();
    let replacement = Block::linear(
        Source::new(Isa::A64, 0x1ffc, add.as_slice()).unwrap(),
        features,
    )
    .unwrap();
    assert_eq!(
        code.publish(replacement).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(Arc::ptr_eq(&original, &code.get(0x1ffc, Isa::A64).unwrap()));
    assert_eq!(code.arena.remaining(), remaining);

    // 真实暂停权已排空执行许可，再改来源/退休；不能在 reader 中替换 owner。
    let pause = control.suspend(|| Ok(())).unwrap();
    segments::words(&space, 0x1ffc, &[0x9100_0400]);
    unsafe { code.validate(&space, 0x1ffc, Isa::A64) };
    assert!(code.get(0x1ffc, Isa::A64).is_none());
    pause.resume().unwrap();
    let changed = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x1ffc, add.as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &changed));
    assert!(Arc::ptr_eq(&changed, &code.get(0x1ffc, Isa::A64).unwrap()));
    assert_eq!(original.source_segments().next().unwrap().1, nop);
    assert_eq!(changed.source_segments().next().unwrap().1, add);
    let pause = control.suspend(|| Ok(())).unwrap();
    segments::words(&space, 0x1ffc, &[0xd503_201f]);
    unsafe { code.validate(&space, 0x1ffc, Isa::A64) };
    assert!(code.get(0x1ffc, Isa::A64).is_none());
    pause.resume().unwrap();
    let crossing = Source::new(Isa::A64, 0x1ffc, [nop, nop].concat()).unwrap();
    let crossing = code
        .publish(Block::linear(crossing, features).unwrap())
        .unwrap();
    assert_eq!(crossing.source_end(), 0x2004);
    assert_eq!(
        crossing.source_segments().next().unwrap().1,
        [nop, nop].concat()
    );
}

#[test]
fn entry_in_the_middle_is_the_cache_key() {
    let features = A64Features::new(false, false);
    let mut code = Code::new(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        None,
    )
    .unwrap();
    // Entry LDAXR at +8, followed by a direct backward branch to RET at +0.
    let words = [0xd65f_03c0u32, 0xd503_201f, 0x885f_fc03, 0x17ff_fffd];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let crate::frontend::Scan::Complete(block) = Block::scan(
        0x1008,
        Source::new(Isa::A64, 0x1000, bytes).unwrap(),
        features,
    )
    .unwrap() else {
        panic!("the provided source covers its backward branch");
    };
    let executable = code.publish(block).unwrap();
    assert_eq!(executable.source_start(), 0x1000);
    assert_eq!(executable.entry(), 0x1008);
    assert!(code.get(0x1000, Isa::A64).is_none());
    assert!(Arc::ptr_eq(
        &executable,
        &code.get(0x1008, Isa::A64).unwrap()
    ));
}

#[test]
fn persistent_candidates_distinguish_entries_within_the_same_source() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let order = [4usize, 8, 3, 7, 2, 6, 1, 5, 0];
    let mut words = [0u32; 9];
    for (from, to) in order.into_iter().enumerate() {
        let delta = to as i64 - from as i64;
        words[from] = 0x1400_0000 | ((delta as u32) & 0x03ff_ffff);
    }
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let block = |entry| {
        let crate::frontend::Scan::Complete(block) =
            Block::scan(entry, source.clone(), features).unwrap()
        else {
            panic!("the direct branch cycle is complete");
        };
        block
    };
    let first = block(0x1000);
    let second = block(0x1010);
    assert_eq!(first.source(), second.source());
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut code = Code::new(target, Code::ARENA_BYTES, directory.path()).unwrap();
    let first = code.publish(first).unwrap();
    code.translator.pool.flush_all();
    let second = code.publish(second).unwrap();
    assert_eq!(first.entry(), 0x1000);
    assert_eq!(second.entry(), 0x1010);
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), 2);
}

#[test]
fn rewritten_pages_bypass_the_persistent_cache() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    // ADD X0, X0, #immediate × 8；RET。
    let block = |immediate: u32| {
        let mut words = vec![0x9100_0000 | (immediate << 10); 8];
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Block::linear(Source::new(Isa::A64, 0x1000, bytes).unwrap(), features).unwrap()
    };
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut code = Code::new(target, Code::ARENA_BYTES, directory.path()).unwrap();
    code.publish(block(1)).unwrap();
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), 1);
    code.revoke(0x1000, Isa::A64);
    let replacement = code.publish(block(2)).unwrap();
    assert_eq!(replacement.entry(), 0x1000);
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), 1);
}

#[test]
fn the_same_pc_has_distinct_isa_owners() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let mut code = Code::new(target, Code::ARENA_BYTES, None).unwrap();
    let a64 = code
        .publish(
            Block::linear(
                Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    let x64 = code
        .publish(
            Block::linear(
                Source::new(Isa::X64, 0x1000, [0x90].as_slice()).unwrap(),
                features,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&a64, &x64));
    assert!(Arc::ptr_eq(&a64, &code.get(0x1000, Isa::A64).unwrap()));
    assert!(Arc::ptr_eq(&x64, &code.get(0x1000, Isa::X64).unwrap()));
}

#[test]
fn partial_source_keeps_missing_edges_in_the_published_artifact() {
    let features = A64Features::new(false, false);
    let mut code = Code::new(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        None,
    )
    .unwrap();
    let block = Block::partial(
        0x1ffc,
        Source::new(Isa::A64, 0x1ffc, 0x885f_fc03u32.to_le_bytes().as_slice()).unwrap(),
        features,
    )
    .unwrap();
    let executable = code.publish(block).unwrap();
    assert_eq!(executable.deferred(), [0x2000]);
    assert!(Arc::ptr_eq(
        &executable,
        &code.get(0x1ffc, Isa::A64).unwrap()
    ));
}

#[test]
fn a_full_arena_is_flushed_back_to_the_resident_fetch_probe() {
    let _execution = source_thread();
    let features = A64Features::new(false, false);
    // One page: the resident fetch probe plus a few small blocks.
    let mut code = Code::new(
        Target::new(features, features).unwrap(),
        rustix::param::page_size(),
        None,
    )
    .unwrap();
    assert!(code.is_empty());
    let fetch = code.fetch();
    let mut published = 0u64;
    let full = loop {
        let pc = 0x1000 + published * 4;
        let source = Source::new(Isa::A64, pc, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
        match code.publish(Block::linear(source, features).unwrap()) {
            Ok(_) => published += 1,
            Err(error) => break error,
        }
    };
    assert_eq!(full.kind(), std::io::ErrorKind::OutOfMemory);
    assert!(published > 0 && !code.is_empty());
    let full_epoch = code.arena_epoch();
    unsafe { code.flush() }.unwrap();
    assert_eq!(code.arena_epoch(), full_epoch + 1);
    assert!(code.is_empty());
    assert!(code.get(0x1000, Isa::A64).is_none());
    assert!(
        Arc::ptr_eq(&fetch, &code.fetch()),
        "the probe stays resident"
    );
    let source = Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
    code.publish(Block::linear(source, features).unwrap())
        .unwrap();
}

#[test]
fn concurrent_same_epoch_full_flushes_coalesce_and_preserve_new_code() {
    let _execution = source_thread();
    let features = A64Features::new(false, false);
    let control = Arc::new(crate::runtime::RunControl::default());
    let code = Arc::new(std::sync::Mutex::new(
        Code::new(
            Target::new(features, features).unwrap(),
            rustix::param::page_size(),
            None,
        )
        .unwrap(),
    ));
    let full_epoch = {
        let mut guard = code.lock().unwrap();
        let mut index = 0u64;
        loop {
            let source = Source::new(
                Isa::A64,
                0x1000 + index * 4,
                0xd503_201fu32.to_le_bytes().as_slice(),
            )
            .unwrap();
            match guard.publish(Block::linear(source, features).unwrap()) {
                Ok(_) => index += 1,
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
                    break guard.arena_epoch();
                }
            }
        }
    };
    let flushes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_published = Arc::new(std::sync::Barrier::new(2));
    let start = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for worker in 0..2 {
        let control = Arc::clone(&control);
        let code = Arc::clone(&code);
        let flushes = Arc::clone(&flushes);
        let first_published = Arc::clone(&first_published);
        let start = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            start.wait();
            if worker == 1 {
                first_published.wait();
            }
            if let Some(pause) = control
                .suspend_if(
                    || code.lock().unwrap().arena_epoch() == full_epoch,
                    || Ok(()),
                )
                .unwrap()
            {
                let mut guard = code.lock().unwrap();
                unsafe { guard.flush() }.unwrap();
                flushes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(guard);
                pause.resume().unwrap();
                let source =
                    Source::new(Isa::A64, 0x2000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
                code.lock()
                    .unwrap()
                    .publish(Block::linear(source, features).unwrap())
                    .unwrap();
            }
            if worker == 0 {
                first_published.wait();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(flushes.load(std::sync::atomic::Ordering::Relaxed), 1);
    let guard = code.lock().unwrap();
    assert_eq!(guard.arena_epoch(), full_epoch + 1);
    assert!(guard.get(0x2000, Isa::A64).is_some());
}

#[test]
fn another_execution_config_retires_x64_artifacts_and_isolates_persistent_cache() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut code = Code::new(target, Code::ARENA_BYTES, directory.path()).unwrap();
    let linear = |isa, bytes: &[u8]| {
        Block::linear(Source::new(isa, 0x1000, bytes).unwrap(), features).unwrap()
    };
    // NOP × 8；RET。
    let x64 = || {
        linear(
            Isa::X64,
            &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xc3],
        )
    };
    let a64 = code
        .publish(linear(Isa::A64, &0xd503_201fu32.to_le_bytes()))
        .unwrap();
    let default = code.publish(x64()).unwrap();
    let native = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        ..ExecutionConfig::default()
    };
    code.select_x64(&native).unwrap();
    assert!(Arc::ptr_eq(&default, &code.get(0x1000, Isa::X64).unwrap()));
    let revision = code.revision();

    let precise = ExecutionConfig {
        nan_mode: 1,
        round_mode: 1,
        tso_mode: 2,
        cpu_features: EXECUTION_CPU_DISABLE_AVX,
        ..native
    };
    code.select_x64(&precise).unwrap();
    assert_ne!(code.revision(), revision);
    assert!(code.get(0x1000, Isa::X64).is_none());
    assert!(Arc::ptr_eq(&a64, &code.get(0x1000, Isa::A64).unwrap()));
    code.translator.pool.flush_all();
    let base_cached = code.translator.pool.len_for(target);
    let recompiled = code.publish(x64()).unwrap();
    let expected = target
        .with_x64_fast_nan(false)
        .with_x64_fast_round(X64FastRound::Precise)
        .with_x64_tso(X64TsoMode::ScalarTso)
        .with_x64_cpu_features(EXECUTION_CPU_DISABLE_AVX);
    assert_eq!(recompiled.target(), expected);
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), base_cached);
    assert_eq!(code.translator.pool.len_for(expected), 1);
}

#[test]
fn publication_loads_the_persistent_artifact_before_compiling() {
    let _execution = source_thread();
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut words = vec![0xd503_201fu32; 8];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let cached = Compiler::compile(source.clone(), target)
        .unwrap()
        .with_trap(0);
    let expected = cached.code().to_vec();
    {
        let cache = Cache::start(target, directory.path()).unwrap();
        cache.store_artifact(cached);
        cache.flush();
    }
    let mut code = Code::new(target, Code::ARENA_BYTES, directory.path()).unwrap();
    code.translator.pool.flush_all();
    let published = code
        .publish(Block::linear(source, features).unwrap())
        .unwrap();
    assert_eq!(published.code_bytes(), expected);
}

#[test]
fn address_space_release_drops_jump_table_leaves_and_rewritten_history() {
    let _execution = source_thread();
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let directory = crate::runtime::cache::tests::Directory::new();
    let mut code = Code::new(target, Code::ARENA_BYTES, directory.path()).unwrap();
    let a64_block = |pc: u64, immediate: u32| {
        let mut words = vec![0x9100_0000 | (immediate << 10); 8];
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Block::linear(Source::new(Isa::A64, pc, bytes).unwrap(), features).unwrap()
    };
    let x64_block = |pc: u64| {
        Block::linear(
            Source::new(
                Isa::X64,
                pc,
                [0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0xc3].as_slice(),
            )
            .unwrap(),
            features,
        )
        .unwrap()
    };
    let pcs = [0x10_1000u64, 0x50_1000u64];
    for pc in pcs {
        let a64 = code.publish(a64_block(pc, 1)).unwrap();
        code.admit_native(&a64).unwrap();
        let x64 = code.publish(x64_block(pc)).unwrap();
        code.admit_native(&x64).unwrap();
    }
    code.translator.pool.flush_all();
    let initial_cached = code.translator.pool.len_for(target);
    code.revoke(pcs[0], Isa::A64);
    assert!(code.rewritten_page(pcs[0]));
    let tables = code.tables();
    let a64_leaves = tables.leaf_ranges(Isa::A64);
    let x64_leaves = tables.leaf_ranges(Isa::X64);
    assert_eq!(a64_leaves.len(), 2);
    assert_eq!(x64_leaves.len(), 2);

    // 普通代码区回收保留同一地址空间的叶与改写页历史。
    unsafe { code.flush() }.unwrap();
    assert_eq!(tables.leaf_ranges(Isa::A64), a64_leaves);
    assert_eq!(tables.leaf_ranges(Isa::X64), x64_leaves);
    assert!(code.rewritten_page(pcs[0]));

    // Arena 已空时整窗释放仍须清掉残留叶映射与改写页历史。
    assert!(code.is_empty());
    assert!(!unsafe { code.release_address_space() }.unwrap());
    assert!(tables.leaf_ranges(Isa::A64).is_empty());
    assert!(tables.leaf_ranges(Isa::X64).is_empty());
    assert!(!code.rewritten_page(pcs[0]));
    for pc in pcs {
        assert_eq!(tables.get(Isa::A64, pc), 0);
        assert_eq!(tables.get(Isa::X64, pc), 0);
    }

    // 同址新代码重新具备持久缓存资格，并可重新建立叶、在非空整窗释放时一并解除映射。
    let fresh = code.publish(a64_block(pcs[0], 2)).unwrap();
    code.admit_native(&fresh).unwrap();
    let fresh_x64 = code.publish(x64_block(pcs[1])).unwrap();
    code.admit_native(&fresh_x64).unwrap();
    code.translator.pool.flush_all();
    assert_eq!(code.translator.pool.len_for(target), initial_cached + 1);
    let active_leaves: Vec<(u64, u64)> = tables
        .leaf_ranges(Isa::A64)
        .into_iter()
        .chain(tables.leaf_ranges(Isa::X64))
        .collect();
    assert_eq!(active_leaves.len(), 2);
    let epoch = code.arena_epoch();
    assert!(unsafe { code.release_address_space() }.unwrap());
    assert_eq!(code.arena_epoch(), epoch + 1);
    assert!(tables.leaf_ranges(Isa::A64).is_empty());
    assert!(tables.leaf_ranges(Isa::X64).is_empty());
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    for (start, end) in active_leaves {
        let prefix = format!("{start:x}-{end:x} ");
        assert!(
            !maps.lines().any(|line| line.starts_with(&prefix)),
            "released leaf mapping still present in /proc/self/maps: {prefix}"
        );
    }
}

#[test]
fn coherence_window_covers_u64_max_and_unadmit_handles_reversed_range() {
    use std::ops::RangeBounds;

    let window = Code::window((u64::MAX - 16)..u64::MAX);
    assert!(window.contains(&(u64::MAX, Isa::A64)));
    assert!(window.contains(&(u64::MAX, Isa::X64)));

    let features = A64Features::new(false, false);
    let mut code = Code::new(
        Target::new(features, features).unwrap(),
        Code::ARENA_BYTES,
        None,
    )
    .unwrap();
    // 逆序/空区间不应在 BTreeSet::range 中触发 Panic。
    code.unadmit(0x2000..0x1000);
    code.unadmit(0x1000..0x1000);
}
