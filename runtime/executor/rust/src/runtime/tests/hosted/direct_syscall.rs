//! 高频 x64 SYSCALL 直达 Sentry（RUN_AFFINE_RET 热路径、SA_RESTART 重启 + D8..D15 保持、
//! 脱绑迁移 `EXECUTION_SYSCALL_RESUME`、`DISABLE_DIRECT_SYSCALL` 回退）与无锁精确
//! `sentry_writes` 区间过滤的端到端 Hosted 验收。
use super::*;
use crate::bootstrap::DescriptorKind;
use asl_abi_shim::{
    EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, EXECUTION_SYSCALL_RESTART,
    EXECUTION_SYSCALL_RESUME, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, ExecutionConfig,
    ExecutionExit, ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments,
    ExecutionStateView,
};
use zerocopy::{FromBytes, IntoBytes};

struct DirectGuest {
    backing: OwnedFd,
}

impl DirectGuest {
    const IMAGE: u64 = 0x10000;
    const CALLER: u64 = 0x11000;
    const X64_CODE: u64 = 0x12000;
    const STATE: u64 = 0x13000;
    const STACK: u64 = 0x14000;
    const SLOT: u64 = 0x1b000;
    const BUF: u64 = 0x1c000;
    const VIEW: u64 = Self::STATE + 0x500;

    fn map(fixture: &Fixture, x64_code: &[u8]) -> Self {
        let image =
            rustix::fs::memfd_create(c"shim-test-direct-exec", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
        let mut config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            nan_mode: 1,
            round_mode: 1,
            bridge_cache: 0,
            ..ExecutionConfig::default()
        };
        config.syscall_map[39] = ExecutionConfig::encode_syscall(libc::SYS_getpid as u16);
        config.syscall_map[0] = ExecutionConfig::encode_syscall(libc::SYS_read as u16);
        config.syscall_map[318] = ExecutionConfig::encode_syscall(libc::SYS_getrandom as u16);
        rustix::io::pwrite(&image, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();

        let backing =
            rustix::fs::memfd_create(c"shim-test-direct-x64", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&backing, 6 * PAGE).unwrap();
        // CALLER: bl IMAGE; mov x8, #SYS_getpid; svc #0
        let caller_words = [
            0x97ff_fc00u32,
            0xd280_0008 | ((libc::SYS_getpid as u32) << 5),
            0xd400_0001,
        ];
        let caller_bytes: Vec<u8> = caller_words
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        rustix::io::pwrite(&backing, &caller_bytes, 0).unwrap();
        rustix::io::pwrite(&backing, x64_code, PAGE).unwrap();
        rustix::io::pwrite(
            &backing,
            ExecutionSegments::default().as_bytes(),
            2 * PAGE + 0x300,
        )
        .unwrap();
        rustix::io::pwrite(
            &backing,
            ExecutionFloatingPoint::default().as_bytes(),
            2 * PAGE + 0x400,
        )
        .unwrap();

        let backing_dup = rustix::io::fcntl_dupfd_cloexec(&backing, 0).unwrap();
        fixture.import_files(
            1,
            2,
            vec![
                (3, 12, DescriptorKind::ExecutionImage as i32, image),
                (4, 13, 0, backing_dup),
            ],
        );
        fixture.map(Self::IMAGE, PAGE, RX, 12, 0, false);
        fixture.map(Self::CALLER, PAGE, RX, 13, 0, false);
        fixture.map(Self::X64_CODE, PAGE, RX, 13, PAGE, false);
        fixture.map(Self::STATE, PAGE, RW, 13, 2 * PAGE, false);
        fixture.map(Self::STACK, PAGE, RW, 13, 3 * PAGE, false);
        fixture.map(Self::SLOT, PAGE, RW, 13, 4 * PAGE, false);
        fixture.map(Self::BUF, PAGE, RW, 13, 5 * PAGE, false);
        let guest = Self { backing };
        guest.set_view_flags(0);
        guest
    }

    fn set_view_flags(&self, flags: u64) {
        let view = ExecutionStateView {
            registers: Self::STATE,
            segments: Self::STATE + 0x300,
            floating_point: Self::STATE + 0x400,
            flags,
            doorbell: 0,
        };
        rustix::io::pwrite(&self.backing, view.as_bytes(), 2 * PAGE + 0x500).unwrap();
    }

    fn set_registers(&self, regs: &ExecutionRegisters) {
        rustix::io::pwrite(&self.backing, regs.as_bytes(), 2 * PAGE).unwrap();
    }

    fn read_registers(&self) -> ExecutionRegisters {
        let mut bytes = [0u8; size_of::<ExecutionRegisters>()];
        assert_eq!(
            rustix::io::pread(&self.backing, &mut bytes, 2 * PAGE).unwrap(),
            bytes.len()
        );
        ExecutionRegisters::read_from_bytes(&bytes).unwrap()
    }
}

/// 等待当前亲和门铃离开 `in_flight` 状态并返回新状态。
fn wait_doorbell(fixture: &Fixture, cid: u32, in_flight: u32, timeout: Duration) -> u32 {
    let doorbell = fixture.tc_word_cid(cid, CONTEXT_SLOT_DOORBELL_OFFSET);
    let deadline = Instant::now() + timeout;
    loop {
        let cur = doorbell.load(Ordering::Acquire);
        let state = cur & DOORBELL_STATE_MASK;
        if state != in_flight {
            return state;
        }
        let waiting = cur | DOORBELL_WAIT_BIT;
        if cur & DOORBELL_WAIT_BIT == 0
            && doorbell
                .compare_exchange(cur, waiting, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "affine doorbell timed out");
        let ts = libc::timespec {
            tv_sec: remaining.as_secs() as _,
            tv_nsec: remaining.subsec_nanos() as _,
        };
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                doorbell.as_ptr(),
                libc::FUTEX_WAIT,
                waiting,
                &ts,
            );
        }
    }
}

fn wake_doorbell(fixture: &Fixture, cid: u32, next_state: u32) {
    let doorbell = fixture.tc_word_cid(cid, CONTEXT_SLOT_DOORBELL_OFFSET);
    let prev = doorbell.swap(next_state, Ordering::AcqRel);
    if prev & DOORBELL_WAIT_BIT != 0 {
        unsafe {
            libc::syscall(libc::SYS_futex, doorbell.as_ptr(), libc::FUTEX_WAKE, 1u32);
        }
    }
}

/// 验证直通 x64 SYSCALL 的 4 条路径：
/// 1) `RUN_AFFINE_RET` 零往返热路径；
/// 2) `SA_RESTART`（`PC = EXECUTION_SYSCALL_RESTART` 且 `FLAG_FP_DIRTY == 0`）重启与 A64 `D8..D15` 保持；
/// 3) 脱绑迁移后经 `EXECUTION_SYSCALL_RESUME` 恢复；
/// 4) `EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL` 强制回落到 A64 调用方。
#[test]
fn direct_x64_syscall_handles_affine_ret_restart_detach_resume_and_disable_flag() {
    let name = format!(
        "{}::direct_x64_syscall_handles_affine_ret_restart_detach_resume_and_disable_flag",
        module_path!().split_once("::hosted::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    // 启用亲和快路径，模拟真实多核 Sentry。
    fixture
        .memory
        .word(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET as u64)
        .store(0, Ordering::Release);

    // x64 程序：
    //   mov eax, 39; syscall; mov rbx, rax    // 1. RUN_AFFINE_RET -> 0x111
    //   mov eax, 39; syscall; mov r12, rax    // 2. SA_RESTART -> RUN_AFFINE_FULL -> 0x222
    //   mov eax, 39; syscall; mov r13, rax    // 3. DETACH + enqueue at RESUME -> 0x333
    //   mov eax, 99; syscall                  // 4. 非白名单退出至 A64 CALLER
    let code: &[u8] = &[
        0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0x48, 0x89, 0xc3, // mov eax,39; syscall; mov rbx,rax
        0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0x49, 0x89, 0xc4, // mov eax,39; syscall; mov r12,rax
        0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0x49, 0x89, 0xc5, // mov eax,39; syscall; mov r13,rax
        0xb8, 99, 0, 0, 0, 0x0f, 0x05, // mov eax,99; syscall
    ];
    let guest = DirectGuest::map(&fixture, code);
    let tid = fixture.start();

    let mut regs = ExecutionRegisters {
        pc: DirectGuest::X64_CODE,
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    regs.gpr[7] = 0xaa;
    regs.vectors[0] = [0x5a; 16];
    guest.set_registers(&regs);

    let mut caller = Fixture::frame(DirectGuest::CALLER);
    caller.sp = DirectGuest::STACK + 0x800;
    caller.gpr[0] = DirectGuest::VIEW;
    let expected_d = caller.q;

    // 首次入队：执行第 1 个直通 getpid。
    fixture.enqueue(&caller, false);
    assert_eq!(
        wait_doorbell(&fixture, CID, DOORBELL_RUN_QUEUED, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    let slot_frame = fixture.read_frame();
    assert_eq!(slot_frame.gpr[8], libc::SYS_getpid as u64);
    assert_eq!(
        slot_frame.pc,
        DirectGuest::IMAGE + EXECUTION_SYSCALL_RESUME as u64
    );
    // 1. RUN_AFFINE_RET 直接回传 0x111，保持 x64 Frame 与亲和状态。
    fixture.memory.write(
        CONTEXT_SLOTS_OFFSET
            + u64::from(CID) * CONTEXT_SLOT_STRIDE
            + CONTEXT_SLOT_RET_VAL_OFFSET as u64,
        0x111u64,
    );
    wake_doorbell(&fixture, CID, DOORBELL_RUN_AFFINE_RET);

    // 执行第 2 个直通 getpid。
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_RUN_AFFINE_RET,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    // 2. 模拟 SA_RESTART：Sentry 把 PC 回退 4 字节至 EXECUTION_SYSCALL_RESTART，
    //    且不置 FLAG_FP_DIRTY，同时改 x8 为 SYS_restart_syscall。
    let mut restart = fixture.read_frame();
    assert_eq!(
        restart.pc,
        DirectGuest::IMAGE + EXECUTION_SYSCALL_RESUME as u64
    );
    restart.pc = DirectGuest::IMAGE + EXECUTION_SYSCALL_RESTART as u64;
    restart.gpr[8] = libc::SYS_restart_syscall as u64;
    fixture.write_frame_cid(CID, &restart);
    fixture
        .tc_word(CONTEXT_SLOT_FLAGS_OFFSET)
        .store(0, Ordering::Relaxed);
    wake_doorbell(&fixture, CID, DOORBELL_RUN_AFFINE_FULL);

    // shim 须推进 PC+=4 回 RESUME 并重发 SYS_restart_syscall。
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_RUN_AFFINE_FULL,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    let restarted = fixture.read_frame();
    assert_eq!(restarted.gpr[8], libc::SYS_restart_syscall as u64);
    assert_eq!(
        restarted.pc,
        DirectGuest::IMAGE + EXECUTION_SYSCALL_RESUME as u64
    );
    // 重启后的 syscall 以 RUN_AFFINE_FULL（PC = RESUME, x0 = 0x222）返回。
    let mut resume_2 = restarted;
    resume_2.gpr[0] = 0x222;
    fixture.write_frame_cid(CID, &resume_2);
    fixture
        .tc_word(CONTEXT_SLOT_FLAGS_OFFSET)
        .store(FLAG_FP_DIRTY, Ordering::Relaxed);
    wake_doorbell(&fixture, CID, DOORBELL_RUN_AFFINE_FULL);

    // 执行第 3 个直通 getpid：以 DETACH 脱绑，再从普通队列在 RESUME 恢复。
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_RUN_AFFINE_FULL,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    let mut detached = fixture.read_frame();
    assert_eq!(detached.gpr[8], libc::SYS_getpid as u64);
    wake_doorbell(&fixture, CID, DOORBELL_DETACHING_SYSCALL);
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_DETACHING_SYSCALL,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    detached.gpr[0] = 0x333;
    fixture.enqueue(&detached, false);

    // 第 4 个 syscall（99 非白名单）退出至 A64 CALLER，CALLER 接着发 A64 SYS_getpid。
    assert_eq!(
        wait_doorbell(&fixture, CID, DOORBELL_RUN_QUEUED, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    let final_a64 = fixture.read_frame();
    assert_eq!(final_a64.pc, DirectGuest::CALLER + 12);
    assert_eq!(final_a64.gpr[0], ExecutionExit::Syscall as u64);
    assert_eq!(final_a64.sp, caller.sp);
    assert_eq!(final_a64.gpr[19..30], caller.gpr[19..30]);
    for (actual, expected) in final_a64.q[8..16].iter().zip(&expected_d[8..16]) {
        assert_eq!(&actual[..8], &expected[..8], "A64 callee-saved D8..D15");
    }
    let x64_after = guest.read_registers();
    assert_eq!(
        (x64_after.gpr[3], x64_after.gpr[12], x64_after.gpr[13]),
        (0x111, 0x222, 0x333)
    );
    assert_eq!(x64_after.gpr[0], 99);
    assert_eq!(x64_after.vectors[0], [0x5a; 16]);

    // 脱绑后再测试 EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL：白名单 39 须直接回到 A64 CALLER。
    wake_doorbell(&fixture, CID, DOORBELL_DETACHING_SYSCALL);
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_DETACHING_SYSCALL,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    guest.set_view_flags(EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL);
    guest.set_registers(&regs);
    fixture.enqueue(&caller, false);
    assert_eq!(
        wait_doorbell(&fixture, CID, DOORBELL_RUN_QUEUED, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_AFFINE
    );
    let disabled_a64 = fixture.read_frame();
    assert_eq!(disabled_a64.pc, DirectGuest::CALLER + 12);
    assert_eq!(disabled_a64.gpr[0], ExecutionExit::Syscall as u64);
    assert_eq!(guest.read_registers().gpr[0], 39);

    wake_doorbell(&fixture, CID, DOORBELL_DETACHING_SYSCALL);
    assert_eq!(
        wait_doorbell(
            &fixture,
            CID,
            DOORBELL_DETACHING_SYSCALL,
            Duration::from_secs(3)
        ),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

/// 精确 `sentry_writes` 区间过滤：目标缓冲不与监视页相交时保留已折叠目标，
/// 仅当 `read` / `getrandom` 的目标区间覆盖监视页时才重验并看到新目标。
#[test]
fn sentry_write_range_filters_unrelated_buffers_and_invalidates_matching_pages() {
    let name = format!(
        "{}::sentry_write_range_filters_unrelated_buffers_and_invalidates_matching_pages",
        module_path!().split_once("::hosted::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    // K = X64_CODE: jmp [rip + (SLOT - (X64_CODE + 6))]
    // F1 = X64_CODE + 0x100: mov eax, 11; syscall (99 -> exit) -> 用 mov eax, 99; mov ebx, 11; syscall
    // F2 = X64_CODE + 0x200: mov eax, 99; mov ebx, 22; syscall
    // F3 = X64_CODE + 0x300: mov eax, 99; mov ebx, 33; syscall
    let f1 = DirectGuest::X64_CODE + 0x100;
    let f2 = DirectGuest::X64_CODE + 0x200;
    let f3 = DirectGuest::X64_CODE + 0x300;
    let mut x64_page = vec![0u8; PAGE as usize];
    let disp = (DirectGuest::SLOT - (DirectGuest::X64_CODE + 6)) as u32;
    x64_page[0..2].copy_from_slice(&[0xff, 0x25]);
    x64_page[2..6].copy_from_slice(&disp.to_le_bytes());
    let stub = |val: u8| [0xbb, val, 0, 0, 0, 0xb8, 99, 0, 0, 0, 0x0f, 0x05];
    x64_page[0x100..0x10c].copy_from_slice(&stub(11));
    x64_page[0x200..0x20c].copy_from_slice(&stub(22));
    x64_page[0x300..0x30c].copy_from_slice(&stub(33));

    // 在 X64_CODE + 0x400 / +0x420 放直通 SYS_read / SYS_getrandom 后经 `jmp r14`
    // 间接跳回已预热的 K（避免直接 `jmp K` 被前端扫描并重新折叠 SLOT）。
    let read_pc = DirectGuest::X64_CODE + 0x400;
    let rand_pc = DirectGuest::X64_CODE + 0x420;
    x64_page[0x400..0x40a].copy_from_slice(&[0xb8, 0, 0, 0, 0, 0x0f, 0x05, 0x41, 0xff, 0xe6]);
    x64_page[0x420..0x42a]
        .copy_from_slice(&[0xb8, 0x3e, 0x01, 0x00, 0x00, 0x0f, 0x05, 0x41, 0xff, 0xe6]);

    let guest = DirectGuest::map(&fixture, &x64_page);
    rustix::io::pwrite(&guest.backing, &f1.to_le_bytes(), 4 * PAGE).unwrap();
    let tid = fixture.start();

    let mut caller = Fixture::frame(DirectGuest::CALLER);
    caller.sp = DirectGuest::STACK + 0x800;
    caller.gpr[0] = DirectGuest::VIEW;

    // 1. 预热 K，折叠 SLOT = F1。
    let mut regs = ExecutionRegisters {
        pc: DirectGuest::X64_CODE,
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    regs.gpr[14] = DirectGuest::X64_CODE;
    guest.set_registers(&regs);
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(guest.read_registers().gpr[3], 11);

    // 2. 直通 SYS_read 写入不相关缓冲 BUF（与监视页 SLOT 无交集）：
    //    即使悄悄改写 SLOT 底层文件，因 BUF 不覆盖 SLOT，不误扫 SLOT（仍执行折叠的 F1=11）。
    regs.pc = read_pc;
    regs.gpr[6] = DirectGuest::BUF;
    regs.gpr[2] = 8;
    guest.set_registers(&regs);
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut resume = fixture.read_frame();
    assert_eq!(resume.gpr[8], libc::SYS_read as u64);
    rustix::io::pwrite(&guest.backing, &f2.to_le_bytes(), 4 * PAGE).unwrap();
    resume.gpr[0] = 8;
    fixture.enqueue(&resume, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(
        guest.read_registers().gpr[3],
        11,
        "unrelated SYS_read buffer must not spuriously invalidate watched SLOT"
    );

    // 3. 直通 SYS_read 目标区间落在 SLOT 上：必须重验并看到新目标 F2=22。
    regs.pc = read_pc;
    regs.gpr[6] = DirectGuest::SLOT;
    regs.gpr[2] = 8;
    guest.set_registers(&regs);
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut resume = fixture.read_frame();
    assert_eq!(resume.gpr[8], libc::SYS_read as u64);
    resume.gpr[0] = 8;
    fixture.enqueue(&resume, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(
        guest.read_registers().gpr[3],
        22,
        "overlapping SYS_read must invalidate watched SLOT"
    );

    // 4. 直通 SYS_getrandom 目标区间落在 SLOT 上：必须重验并看到新目标 F3=33。
    regs.pc = rand_pc;
    regs.gpr[7] = DirectGuest::SLOT;
    regs.gpr[6] = 8;
    guest.set_registers(&regs);
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut resume = fixture.read_frame();
    assert_eq!(resume.gpr[8], libc::SYS_getrandom as u64);
    rustix::io::pwrite(&guest.backing, &f3.to_le_bytes(), 4 * PAGE).unwrap();
    resume.gpr[0] = 8;
    fixture.enqueue(&resume, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(
        guest.read_registers().gpr[3],
        33,
        "overlapping SYS_getrandom must invalidate watched SLOT"
    );

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
