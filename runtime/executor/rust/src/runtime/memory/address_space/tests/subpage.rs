//! 16 KiB 宿主子页 4 KiB 虚拟化模拟单元测试与端到端 Soft-MMU 执行测试（可在 4 KiB 内核/QEMU 上运行）。
mod execution;

use super::*;
use crate::{
    backend::Compiler,
    ir::ExitKind,
    runtime::{
        ExecutionThread, Stop,
        memory::{AliasResolution, subpage::SubpageTable},
        signal::{NativeOutcome, SoftMmuTrapKind},
    },
    soft_mmu::{
        PTE_ALIAS_RESIDENT, PTE_DIRECT_WINDOW, PTE_EFF_R, PTE_EFF_W, PTE_LOGICAL_R, PTE_LOGICAL_W,
        PTE_NON_UNIFORM, PTE_WATCHED, SoftMmuMode,
    },
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

const H16K: u64 = 16384;
const SIM_CAPACITY: usize = 64 * PAGE as usize;
const SIM_STUB: u64 = 1 << 47;

fn sim_space(table: Arc<Table>, pool_slots: usize, vma_budget: usize) -> AddressSpace {
    AddressSpace::new_simulated_16k(
        SIM_CAPACITY,
        SIM_STUB..SIM_STUB + 2 * H16K,
        table,
        pool_slots * H16K as usize,
        vma_budget,
    )
    .unwrap()
}

fn translate(space: &AddressSpace, guest_addr: u64) -> u64 {
    let pte = space.pte_for(guest_addr).expect("guest addr in bounds");
    if pte == 0 {
        return space.window_base().unwrap() + guest_addr;
    }
    assert_ne!(
        pte & PTE_ALIAS_RESIDENT,
        0,
        "guest {guest_addr:#x} not resident: pte={pte:#x}"
    );
    SubpageTable::translate_host(space.window_base().unwrap(), guest_addr, pte)
}

#[test]
fn reconcile_four_state_transitions_and_private_cow_preservation() {
    let _exec = ExecutionThread::new().unwrap();
    let mut space = sim_space(Arc::new(Table::default()), 32, 32);

    // 1. 16 KiB 对齐匿名映射 -> Uniform（`PTE == 0` 零脏页契约，主窗口 RW）。
    Fixture::anonymous(&mut space, 0, H16K, RW);
    for idx in 0..4u64 {
        let addr = idx * PAGE;
        assert_eq!(
            space.pte_for(addr).unwrap(),
            0,
            "Uniform page must keep PTE == 0"
        );
        Fixture::store(translate(&space, addr), (0x11 * (idx + 1)) as u8);
    }
    assert_eq!(space.alias_pool_live_slots(), 0);

    // 2. 仅将子页 0 降为只读：匿名 RW 兄弟不能进 M1，必须降格为 M2 且抢救全部 4 个子页的脏字节。
    assert!(space.edit_requires_pre_suspend(
        libc::SYS_mprotect,
        [0, PAGE, libc::PROT_READ as u64, 0, 0, 0]
    ));
    unsafe { space.protect(0, PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("---p")
    );
    for idx in 0..4u64 {
        let addr = idx * PAGE;
        let pte = space.pte_for(addr).unwrap();
        assert_ne!(pte & PTE_NON_UNIFORM, 0);
        assert_ne!(pte & PTE_ALIAS_RESIDENT, 0);
        assert_eq!(pte & PTE_DIRECT_WINDOW, 0);
        assert_ne!(pte & PTE_EFF_R, 0);
        assert_eq!(pte & PTE_EFF_W != 0, idx != 0);
        assert_eq!(
            Fixture::byte(translate(&space, addr)),
            (0x11 * (idx + 1)) as u8
        );
    }
    assert_eq!(
        space.alias_pool_live_slots(),
        1,
        "4 个同宿主页匿名子页共享 1 个 PrivateAnon 槽"
    );

    // 3. 仅覆盖子页 0 为新的匿名 RW 页：子页 0 必须清零，兄弟子页 1..3 保持原脏数据。
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    assert_eq!(Fixture::byte(translate(&space, 0)), 0);
    for idx in 1..4u64 {
        assert_eq!(
            Fixture::byte(translate(&space, idx * PAGE)),
            (0x11 * (idx + 1)) as u8
        );
    }

    // 4. 局部 unmap 子页 1：仅清空子页 1 PTE，其余子页存活；全部 unmap 后回归 Empty 且释放别名槽。
    unsafe { space.unmap(PAGE, PAGE) }.unwrap();
    assert_eq!(space.pte_for(PAGE).unwrap(), 0);
    assert_eq!(Fixture::byte(translate(&space, 2 * PAGE)), 0x33);
    assert_eq!(Fixture::byte(translate(&space, 3 * PAGE)), 0x44);

    unsafe { space.unmap(0, H16K) }.unwrap();
    for idx in 0..4u64 {
        assert_eq!(space.pte_for(idx * PAGE).unwrap(), 0);
    }
    assert_eq!(space.alias_pool_live_slots(), 0);
}

#[test]
fn partial_overwrite_of_uniform_anon_preserves_surviving_siblings() {
    let _exec = ExecutionThread::new().unwrap();
    let mut space = sim_space(Arc::new(Table::default()), 32, 32);

    Fixture::anonymous(&mut space, 0, H16K, RW);
    for idx in 0..4u64 {
        Fixture::store(translate(&space, idx * PAGE), (0xa0 + idx) as u8);
    }
    // 对 Uniform 宿主页仅替换子页 0：必须保护兄弟子页 1..3 不被整页 replace 清零。
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    assert_eq!(Fixture::byte(translate(&space, 0)), 0);
    assert_eq!(Fixture::byte(translate(&space, PAGE)), 0xa1);
    assert_eq!(Fixture::byte(translate(&space, 2 * PAGE)), 0xa2);
    assert_eq!(Fixture::byte(translate(&space, 3 * PAGE)), 0xa3);
}

#[test]
fn strict_m1_shared_backing_and_reject_holes() {
    let _exec = ExecutionThread::new().unwrap();
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    // 16 KiB 对齐 MAP_SHARED RW -> Uniform。
    unsafe { space.map(Fixture::arguments(0, H16K, RW, SHARED, 0)) }.unwrap();
    assert_eq!(space.alias_pool_live_slots(), 0);

    // 降权子页 0 为 PROT_READ：全部 4 子页映射且可读 + MAP_SHARED 同后备 -> M1（主窗口 PROT_READ，只读子页 PTE == 0）。
    unsafe { space.protect(0, PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("r--s")
    );
    assert_eq!(
        space.pte_for(0).unwrap(),
        0,
        "M1 RO subpage must keep PTE == 0"
    );

    let pte1 = space.pte_for(PAGE).unwrap();
    assert_eq!(pte1 & PTE_DIRECT_WINDOW, 0);
    assert_ne!(pte1 & PTE_ALIAS_RESIDENT, 0);
    assert_ne!(pte1 & PTE_EFF_W, 0);
    assert_eq!(Fixture::byte(translate(&space, PAGE)), 2);
    Fixture::store(translate(&space, PAGE), 0x7e);
    // 经可写共享别名槽写入后，主窗口只读视图立即可见同一物理页。
    assert_eq!(Fixture::byte(space.window_base().unwrap() + PAGE), 0x7e);

    // unmap 子页 3 制造空洞：严格 M1 不允许空洞，必须立即降级 M2（主窗口 PROT_NONE）。
    unsafe { space.unmap(3 * PAGE, PAGE) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("---p")
    );
    assert_eq!(space.pte_for(3 * PAGE).unwrap(), 0);
    assert_eq!(Fixture::byte(translate(&space, 0)), 1);
    assert_eq!(Fixture::byte(translate(&space, PAGE)), 0x7e);
}

#[test]
fn vvar_vdso_uniform_and_mixed_fd_ro_private_rw_shared_stay_m1() {
    let _exec = ExecutionThread::new().unwrap();
    // 同一 inode 的 O_RDONLY 与 O_RDWR 两个不同打开描述（模拟 Sentry 段映射）。
    let mut fds = Fixture::opened(4, &[rustix::fs::OFlags::RDONLY, rustix::fs::OFlags::RDWR]);
    let rw_fd = fds.pop().unwrap();
    let ro_fd = fds.pop().unwrap();
    let table = Arc::new(Table::seeded(10, 1, Arc::new(ro_fd)).unwrap());
    assert_eq!(
        table
            .updated(Update {
                base_revision: 0,
                revision: 1,
                descriptors: vec![(2, 0, 0)],
                upsert: vec![(11, 2)],
                removed: vec![],
                retired: vec![],
                files: vec![rw_fd],
            })
            .unwrap(),
        1
    );
    let mut space = sim_space(table, 32, 32);

    // 1. [vvar(4K RO) + vdso(12K RX)] 同后备不同 EXEC 位 -> 硬件 Uniform（主窗口 r--p，全 PTE == 0，0 别名槽）。
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    unsafe { space.map([0, PAGE, libc::PROT_READ as u64, PRIVATE as u64, 10, 0]) }.unwrap();
    unsafe { space.map([PAGE, 3 * PAGE, rx as u64, PRIVATE as u64, 10, PAGE]) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("r--p")
    );
    assert_eq!(space.alias_pool_live_slots(), 0);
    for idx in 0..4u64 {
        assert_eq!(space.pte_for(idx * PAGE).unwrap(), 0);
        assert_eq!(
            Fixture::byte(space.window_base().unwrap() + idx * PAGE),
            idx as u8 + 1
        );
    }

    // 2. ELF/PE 节边界：子页 0..2 为 RO(MAP_PRIVATE, O_RDONLY FD=10)，子页 3 为 RW(MAP_SHARED, O_RDWR FD=11)
    //    -> 命中 M1（主窗口 r--p 零 EPERM，子页 0..2 PTE == 0，子页 3 走可写共享别名槽）。
    unsafe { space.map([3 * PAGE, PAGE, RW as u64, SHARED as u64, 11, 3 * PAGE]) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("r--p")
    );
    for idx in 0..3u64 {
        assert_eq!(space.pte_for(idx * PAGE).unwrap(), 0);
    }
    let pte3 = space.pte_for(3 * PAGE).unwrap();
    assert_ne!(pte3 & PTE_NON_UNIFORM, 0);
    assert_ne!(pte3 & PTE_ALIAS_RESIDENT, 0);
    assert_ne!(pte3 & PTE_EFF_W, 0);
    Fixture::store(translate(&space, 3 * PAGE), 0x42);
    assert_eq!(Fixture::byte(space.window_base().unwrap() + 3 * PAGE), 0x42);
}

#[test]
fn alias_pool_extent_coalescing_eviction_refill_and_pread_fallback() {
    let _exec = ExecutionThread::new().unwrap();
    let file = Fixture::opened(20, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 8, 6);

    // 映射 16 页非 16 KiB 对齐只读可执行文件（偏移 0x1000，跨越 5 个宿主页）：Extent Coalescing 压低 VMA 数。
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    unsafe { space.map(Fixture::arguments(PAGE, 16 * PAGE, rx, PRIVATE, PAGE)) }.unwrap();
    assert!(
        space.alias_pool_vma_count() <= 2,
        "expected coalesced extent VMA <= 2, got {}",
        space.alias_pool_vma_count()
    );
    assert_eq!(space.read_code(PAGE, 4).unwrap(), [2, 2, 2, 2]);
    assert_eq!(space.read_code(16 * PAGE, 4).unwrap(), [17, 17, 17, 17]);

    // 额外固定一个匿名私有 RW 槽，验证淘汰绝不驱逐私有槽。
    Fixture::anonymous(&mut space, 24 * PAGE, PAGE, RW);
    Fixture::store(translate(&space, 24 * PAGE), 0x5c);

    // 淘汰冷 25% 共享槽：至少淘汰 1 个共享槽，匿名私有槽仍驻留且字节无损。
    let evicted = space.evict_alias_pool_cold().unwrap();
    assert!(evicted >= 1);
    assert_ne!(space.pte_for(24 * PAGE).unwrap() & PTE_ALIAS_RESIDENT, 0);
    assert_eq!(Fixture::byte(translate(&space, 24 * PAGE)), 0x5c);

    // 找一个已被淘汰的非驻留只读文件子页：read_code 走 pread 回退且不重新分配别名槽。
    let evicted_guest = (1..=16u64)
        .map(|i| i * PAGE)
        .find(|&addr| space.pte_for(addr).unwrap() & PTE_ALIAS_RESIDENT == 0)
        .expect("at least one shared subpage should be evicted");
    let slots_before = space.alias_pool_live_slots();
    let expected_byte = (evicted_guest / PAGE) as u8 + 1;
    assert_eq!(
        space.read_code(evicted_guest, 4).unwrap(),
        [expected_byte; 4]
    );
    assert_eq!(
        space.alias_pool_live_slots(),
        slots_before,
        "pread fallback must not allocate AliasPool slots"
    );

    // 按需回填该子页：ensure_alias_resident 重新建立驻留槽并恢复 PTE_EFF_R。
    let res = space
        .ensure_alias_resident(evicted_guest + 16, false, false, false)
        .unwrap();
    let AliasResolution::Resident(host_va) = res else {
        panic!("expected Resident after refill, got {res:?}");
    };
    assert_eq!(Fixture::byte(host_va), expected_byte);
    assert_ne!(space.pte_for(evicted_guest).unwrap() & PTE_EFF_R, 0);
}

#[test]
fn watch_m2_zero_syscall_dc_civac_and_full_guest_unmap() {
    let _exec = ExecutionThread::new().unwrap();
    let mut space = sim_space(Arc::new(Table::default()), 32, 32);

    let rwx = RW | libc::PROT_EXEC;
    Fixture::anonymous(&mut space, PAGE, PAGE, rwx);
    assert!(space.needs_watch_suspend(PAGE..2 * PAGE));
    assert!(space.data_needs_watch_suspend(PAGE..2 * PAGE).unwrap());
    space.watch_code(PAGE..2 * PAGE).unwrap();
    assert!(!space.needs_watch_suspend(PAGE..2 * PAGE));
    let pte = space.pte_for(PAGE).unwrap();
    assert_ne!(pte & PTE_WATCHED, 0);
    assert_ne!(pte & PTE_EFF_R, 0);
    assert_eq!(pte & PTE_EFF_W, 0);
    assert_ne!(pte & (PTE_LOGICAL_R | PTE_LOGICAL_W), 0);

    // 普通写返回 WatchedWrite；DC CIVAC（cache_op=true）返回可写别名且不解除写监视。
    assert_eq!(
        space
            .ensure_alias_resident(PAGE + 64, true, false, false)
            .unwrap(),
        AliasResolution::WatchedWrite(PAGE)
    );
    let AliasResolution::Resident(civac_va) = space
        .ensure_alias_resident(PAGE + 64, true, true, false)
        .unwrap()
    else {
        panic!("DC CIVAC on watched M2 page must resolve to writable alias");
    };
    assert!(space.watches(PAGE..2 * PAGE));
    assert_eq!(space.pte_for(PAGE).unwrap() & PTE_EFF_W, 0);
    assert_eq!(civac_va, translate(&space, PAGE + 64));

    // unwatch_code 原子恢复 EFF_W。
    assert!(space.unwatch_code(PAGE + 64).unwrap());
    assert_eq!(space.pte_for(PAGE).unwrap() & PTE_WATCHED, 0);
    assert_ne!(space.pte_for(PAGE).unwrap() & PTE_EFF_W, 0);

    // 整窗归还清零全部 PTE 与别名槽。
    unsafe { space.unmap(0, SIM_CAPACITY as u64) }.unwrap();
    assert_eq!(space.pte_for(PAGE).unwrap(), 0);
    assert_eq!(space.alias_pool_live_slots(), 0);
}

#[test]
fn single_step_soft_mmu_executes_m2_aligned_and_cross_4k_accesses() {
    let mut execution = ExecutionThread::new().unwrap();
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    // 在两个不连续后备的 M2 子页上布置跨 4 KiB 边界数据：0x1000（匿名 RW）紧邻 0x2000（私有文件 RW）。
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    unsafe { space.map(Fixture::arguments(2 * PAGE, PAGE, RW, PRIVATE, 0)) }.unwrap();
    let va_p0 = translate(&space, PAGE);
    let va_p1 = translate(&space, 2 * PAGE);
    assert_ne!(va_p0 + PAGE, va_p1, "M2 pages must have disjoint host VAs");

    // 写入跨 4 KiB 边界的 16 字节模式：0x1ff8..0x2008。
    let pattern_lo: u64 = 0x1122_3344_5566_7788;
    let pattern_hi: u64 = 0x99aa_bbcc_ddee_ff00;
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&pattern_lo.to_le_bytes());
    buf[8..].copy_from_slice(&pattern_hi.to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr(), (va_p0 + PAGE - 8) as *mut u8, 8);
        std::ptr::copy_nonoverlapping(buf.as_ptr().add(8), va_p1 as *mut u8, 8);
    }

    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let window_base = space.window_base().unwrap();
    let window_size = space.capacity().unwrap();
    let page_table = space.page_table_base();
    let alias_pool = space.alias_pool_range();

    // 1. 跨 4 KiB 边界 8 字节读：`LDR X1, [X0]` @ X0 = 0x1ffc（4B 在 P0，4B 在 P1）。
    let ldr_x1 = Compiler::compile_with(
        Source::new(Isa::A64, 0x8000, 0xf940_0001u32.to_le_bytes().as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = 2 * PAGE - 4;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&ldr_x1, &mut frame, window_base, alias_pool.clone()) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    let expected_cross8 = u64::from_le_bytes(buf[4..12].try_into().unwrap());
    assert_eq!(frame.gpr[1], expected_cross8);

    // 2. 跨 4 KiB 边界 16 字节写回对存储：`STP X1, X2, [X0], #16` @ X0 = 0x1ff8。
    let stp_post = Compiler::compile_with(
        Source::new(Isa::A64, 0x8004, 0xa881_0801u32.to_le_bytes().as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = 2 * PAGE - 8;
    frame.gpr[1] = 0xdead_beef_cafe_babe;
    frame.gpr[2] = 0x0123_4567_89ab_cdef;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome = unsafe {
        execution.run_single_step(&stp_post, &mut frame, window_base, alias_pool.clone())
    }
    .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    assert_eq!(
        frame.gpr[0],
        2 * PAGE + 8,
        "post-index writeback must advance X0"
    );
    let got_lo = unsafe { ((va_p0 + PAGE - 8) as *const u64).read_unaligned() };
    let got_hi = unsafe { (va_p1 as *const u64).read_unaligned() };
    assert_eq!(got_lo, 0xdead_beef_cafe_babe);
    assert_eq!(got_hi, 0x0123_4567_89ab_cdef);

    // 3. 跨 4 KiB 边界 P1 只读故障：P0（0x1ff8）不得被部分写入，故障精确报告 guest_ea == 0x2000。
    unsafe { space.protect(2 * PAGE, PAGE, libc::PROT_READ) }.unwrap();
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = 2 * PAGE - 8;
    frame.gpr[1] = 0xaaaa_aaaa_aaaa_aaaa;
    frame.gpr[2] = 0xbbbb_bbbb_bbbb_bbbb;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&stp_post, &mut frame, window_base, alias_pool) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::SoftMmuTrap {
            kind: SoftMmuTrapKind::SlowWrite,
            guest_ea: 2 * PAGE,
        }
    );
    assert_eq!(
        frame.gpr[0],
        2 * PAGE - 8,
        "base register must stay rolled back on P1 fault"
    );
    assert_eq!(
        unsafe { ((va_p0 + PAGE - 8) as *const u64).read_unaligned() },
        0xdead_beef_cafe_babe,
        "P0 must not suffer partial store when P1 lacks write permission"
    );
}

#[test]
fn large_window_guards_negative_4gib_below_window_base_from_subpage_table() {
    let capacity = 1usize << 30;
    let space = AddressSpace::new_simulated_16k(
        capacity,
        SIM_STUB..SIM_STUB + 2 * H16K,
        Arc::new(Table::default()),
        16 * H16K as usize,
        16,
    )
    .unwrap();
    let window_base = space.window_base().unwrap();
    let page_table = space.page_table_base();
    let alias_pool = space.alias_pool_range().unwrap();
    let lower_guard = (window_base - (4u64 << 30))..window_base;
    assert!(
        !lower_guard.contains(&page_table),
        "SubpageTable {page_table:#x} must not sit inside lower 4 GiB guard {lower_guard:#x?}"
    );
    assert!(
        !lower_guard.contains(&alias_pool.start),
        "AliasPool {alias_pool:#x?} must not sit inside lower 4 GiB guard {lower_guard:#x?}"
    );
    for probe in [
        window_base.wrapping_add(0xffff_ffff_dead_beef) & !(PAGE - 1),
        window_base - PAGE,
        window_base - (4u64 << 30),
        window_base + capacity as u64,
        window_base + capacity as u64 + (4u64 << 30) - PAGE,
    ] {
        assert_eq!(
            Fixture::permissions(probe).as_deref(),
            Some("---p"),
            "guard address {probe:#x} around window_base={window_base:#x} must be PROT_NONE"
        );
    }
}

#[test]
fn alias_pool_rebind_on_protect_and_replace_releases_slots_and_fd() {
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let resource = table.get(10).unwrap();
    let weak = Arc::downgrade(&resource);
    let fd = resource.file().as_raw_fd();
    drop(resource);
    let mut space = sim_space(Arc::clone(&table), 32, 32);
    // 1. M2 共享映射 -> 3 个子页共享 1 个 RW AliasPool 槽。
    unsafe { space.map(Fixture::arguments(0, 3 * PAGE, RW, SHARED, PAGE)) }.unwrap();
    assert_eq!(space.alias_pool_live_slots(), 1);
    // 2. 子页 1 降为只读：重绑到新 RO 槽时必须从原 RW 槽摘除 `vpn=1`。
    unsafe { space.protect(PAGE, PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(space.alias_pool_live_slots(), 2);
    // 3. 子页 1 替换为匿名页并注销 FD 表项。
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    Fixture::retired(&table);
    // 4. 解除剩余两个文件子页后，原 RW 槽与文件 FD 必须全部归零释放。
    unsafe { space.unmap(0, PAGE) }.unwrap();
    assert!(weak.upgrade().is_some());
    unsafe { space.unmap(2 * PAGE, PAGE) }.unwrap();
    assert_eq!(space.alias_pool_live_slots(), 1);
    assert!(weak.upgrade().is_none());
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
    unsafe { space.unmap(PAGE, PAGE) }.unwrap();
    assert_eq!(space.alias_pool_live_slots(), 0);
}

#[test]
fn pinned_protocol_subpage_unmap_returns_ebusy_before_stub_alignment_einval() {
    let file = Fixture::opened(8, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = sim_space(Arc::clone(&table), 16, 16);
    unsafe { space.map(Fixture::arguments(SIM_STUB, H16K, RW, SHARED, 0)) }.unwrap();
    space.pin_protocol(&[SIM_STUB..SIM_STUB + H16K]).unwrap();
    let unmap_pinned = unsafe { space.unmap(SIM_STUB, PAGE) }.unwrap_err();
    assert_eq!(unmap_pinned.original().raw_os_error(), Some(libc::EBUSY));
    let unmap_unpinned = unsafe { space.unmap(SIM_STUB + H16K, PAGE) }.unwrap_err();
    assert_eq!(unmap_unpinned.original().raw_os_error(), Some(libc::EINVAL));
}

#[test]
fn subpage_protect_narrows_by_intersection_and_unmaps_disjoint() {
    let _exec = ExecutionThread::new().unwrap();
    let mut space = sim_space(Arc::new(Table::default()), 32, 32);
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    let rwx = RW | libc::PROT_EXEC;

    // 1. Uniform RW 整页收到 ProtectIfMapped(RX)（模拟 RW -> RWX 懒提权后再 RWX -> RX）：
    //    必须原地收窄为只读 Uniform（不授予 EXEC、不报 EACCES），数据保持完好。
    Fixture::anonymous(&mut space, 0, H16K, RW);
    Fixture::store(translate(&space, 0), 0x3a);
    unsafe { space.protect(0, H16K, rx) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap()).as_deref(),
        Some("r--p")
    );
    assert_eq!(
        space.mapping(0).unwrap().unwrap().protection,
        libc::PROT_READ
    );
    assert_eq!(Fixture::byte(translate(&space, 0)), 0x3a);

    // 2. 混合 M2 宿主页含 [RWX, RW, X, <hole>]：按 RW 收窄后 RWX->RW、RW 保持、X 无交集解除映射。
    Fixture::anonymous(&mut space, H16K, PAGE, rwx);
    Fixture::anonymous(&mut space, H16K + PAGE, PAGE, RW);
    Fixture::anonymous(&mut space, H16K + 2 * PAGE, PAGE, libc::PROT_EXEC);
    Fixture::store(translate(&space, H16K), 0x71);
    Fixture::store(translate(&space, H16K + PAGE), 0x82);
    unsafe { space.protect(H16K, H16K, RW) }.unwrap();
    assert_eq!(space.mapping(H16K).unwrap().unwrap().protection, RW);
    assert_eq!(space.mapping(H16K + PAGE).unwrap().unwrap().protection, RW);
    assert!(space.mapping(H16K + 2 * PAGE).unwrap().is_none());
    assert_eq!(space.pte_for(H16K + 2 * PAGE).unwrap(), 0);
    assert_eq!(Fixture::byte(translate(&space, H16K)), 0x71);
    assert_eq!(Fixture::byte(translate(&space, H16K + PAGE)), 0x82);

    // 3. Uniform -> Empty：整张 16 KiB 为纯写页，按 RX 收窄后全 4 子页交集为空，主窗口须重置为 PROT_NONE。
    Fixture::anonymous(&mut space, 2 * H16K, H16K, libc::PROT_WRITE);
    unsafe { space.protect(2 * H16K, H16K, rx) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap() + 2 * H16K).as_deref(),
        Some("---p")
    );
    for idx in 0..4u64 {
        assert!(space.mapping(2 * H16K + idx * PAGE).unwrap().is_none());
        assert_eq!(space.pte_for(2 * H16K + idx * PAGE).unwrap(), 0);
    }

    // 4. Uniform -> M2：整张 16 KiB 为纯写页，仅子页 0 按 RX 收窄（交集为空解除映射），
    //    主窗口须退为 PROT_NONE 且存活兄弟子页 1..3 保持数据完好。
    Fixture::anonymous(&mut space, 3 * H16K, H16K, libc::PROT_WRITE);
    for idx in 0..4u64 {
        Fixture::store(translate(&space, 3 * H16K + idx * PAGE), (0xc0 + idx) as u8);
    }
    unsafe { space.protect(3 * H16K, PAGE, rx) }.unwrap();
    assert_eq!(
        Fixture::permissions(space.window_base().unwrap() + 3 * H16K).as_deref(),
        Some("---p")
    );
    assert!(space.mapping(3 * H16K).unwrap().is_none());
    assert_eq!(space.pte_for(3 * H16K).unwrap(), 0);
    for idx in 1..4u64 {
        let addr = 3 * H16K + idx * PAGE;
        assert_eq!(
            space.mapping(addr).unwrap().unwrap().protection,
            libc::PROT_WRITE
        );
        assert_eq!(Fixture::byte(translate(&space, addr)), (0xc0 + idx) as u8);
    }
}
