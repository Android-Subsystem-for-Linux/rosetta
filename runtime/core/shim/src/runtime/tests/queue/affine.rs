//! 亲和门铃状态机、两步安全脱绑、suspend 排空与跨线程 FP 同步测试。
use super::*;

#[test]
fn affine_ret_full_and_sentry_initiated_detach_preserve_state_and_owner_invariants() {
    if Fixture::child(
        "affine::affine_ret_full_and_sentry_initiated_detach_preserve_state_and_owner_invariants",
    ) {
        return;
    }
    let fixture = Fixture::new();
    fixture
        .peer
        .word(DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET)
        .store(0, Ordering::Release);
    {
        let queue = fixture.queue_with_sleep(100_000_000).unwrap();
        let control = RunControl::default();
        let peer = fixture.peer;
        let input = Fixture::frame(0x3141_5926);
        let mut full_regs = Fixture::frame(0x2718_2818);
        // 故意保留不同的本地 FP，在 FLAG_FP_DIRTY=0 时验证不会覆盖本地 FP。
        full_regs.q = input.q;
        full_regs.fpsr = input.fpsr;
        full_regs.fpcr = input.fpcr;
        peer.seed(5, &input);
        peer.enqueue(5);

        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut worker = fixture.thread(&queue, 0);
                // 1. 首次经队列认领，完成后进入 DONE_SYSCALL_AFFINE。
                let ctx = worker.wait(&control).unwrap().unwrap();
                assert_eq!(ctx.id(), 5);
                assert_eq!(ctx.frame(), &input);
                ctx.complete(Stop::Boundary(ExitKind::Syscall), &control)
                    .unwrap();

                // 2. RUN_AFFINE_RET：只改 X0，其余寄存器与 FP 全保留。
                let ctx = worker.wait(&control).unwrap().unwrap();
                assert_eq!(ctx.id(), 5);
                let mut after_ret = input.clone();
                after_ret.gpr[0] = 0xfeed_face_cafe_beef;
                assert_eq!(ctx.frame(), &after_ret);
                ctx.complete(Stop::Boundary(ExitKind::Syscall), &control)
                    .unwrap();

                // 3. RUN_AFFINE_FULL（FLAG_FP_DIRTY=0）：重载 GP/SP/PC/PSTATE/TLS，保留本地 FP。
                let ctx = worker.wait(&control).unwrap().unwrap();
                assert_eq!(ctx.id(), 5);
                assert_eq!(ctx.frame(), &full_regs);
                ctx.complete(Stop::Boundary(ExitKind::Syscall), &control)
                    .unwrap();

                // 4. Sentry 主动发 DETACHING_SYSCALL | WaitBit：脱绑回落队列直至 stop。
                assert!(worker.wait(&control).unwrap().is_none());
            });

            // 回合 1 -> 发 RUN_AFFINE_RET。
            peer.wait_doorbell(5, DOORBELL_DONE_SYSCALL_AFFINE);
            assert_eq!(
                peer.tc_word(5, CONTEXT_SLOT_OWNER_TID_OFFSET)
                    .load(Ordering::Acquire),
                0
            );
            peer.tc_wide(5, CONTEXT_SLOT_RET_VAL_OFFSET)
                .store(0xfeed_face_cafe_beef, Ordering::Relaxed);
            peer.tc_word(5, CONTEXT_SLOT_DOORBELL_OFFSET)
                .store(DOORBELL_RUN_AFFINE_RET, Ordering::Release);

            // 回合 2 -> 发 RUN_AFFINE_FULL（写脏共享 FP 但不置 FLAG_FP_DIRTY，验证跳过 FP 重载）。
            peer.wait_doorbell(5, DOORBELL_DONE_SYSCALL_AFFINE);
            let mut poisoned_fp = full_regs.clone();
            poisoned_fp.q[0][0] ^= 0xff;
            peer.write_frame(5, &poisoned_fp);
            peer.tc_word(5, CONTEXT_SLOT_FLAGS_OFFSET)
                .store(0, Ordering::Relaxed);
            peer.tc_word(5, CONTEXT_SLOT_DOORBELL_OFFSET)
                .store(DOORBELL_RUN_AFFINE_FULL, Ordering::Release);

            // 回合 3 -> Sentry 发起 DETACHING_SYSCALL | WaitBit，等待执行线程完成脱绑。
            peer.wait_doorbell(5, DOORBELL_DONE_SYSCALL_AFFINE);
            let doorbell = peer.tc_word(5, CONTEXT_SLOT_DOORBELL_OFFSET);
            assert!(
                doorbell
                    .compare_exchange(
                        DOORBELL_DONE_SYSCALL_AFFINE,
                        DOORBELL_DETACHING_SYSCALL | DOORBELL_WAIT_BIT,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
            );
            peer.wait_doorbell(5, DOORBELL_DONE_SYSCALL_DETACHED);
            assert_eq!(
                peer.tc_word(5, CONTEXT_SLOT_OWNER_TID_OFFSET)
                    .load(Ordering::Acquire),
                INVALID_THREAD_ID
            );
            assert_eq!(
                peer.tc_word(5, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET)
                    .load(Ordering::Acquire),
                0
            );

            control.request_stop().unwrap();
            while !worker.is_finished() {
                queue.wake_for_shutdown().unwrap();
                thread::yield_now();
            }
            worker.join().unwrap();
        });
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn suspend_drains_affine_spin_and_cross_thread_last_owner_reloads_fp() {
    if Fixture::child("affine::suspend_drains_affine_spin_and_cross_thread_last_owner_reloads_fp") {
        return;
    }
    let fixture = Fixture::new();
    fixture
        .peer
        .word(DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET)
        .store(0, Ordering::Release);
    {
        let queue = fixture.queue_with_sleep(100_000_000).unwrap();
        let control = RunControl::default();
        let peer = fixture.peer;
        let frame_a = Fixture::frame(0xaaaa_1111);
        let mut frame_b = Fixture::frame(0xbbbb_2222);
        frame_b.q = [[0x5au8; 16]; 32];
        frame_b.fpsr = 0x0000_0010;
        frame_b.fpcr = 0x0080_0000;

        peer.seed(6, &frame_a);
        peer.enqueue(6);

        thread::scope(|scope| {
            let worker0 = scope.spawn(|| {
                let mut worker = fixture.thread(&queue, 0);
                let mut ctx = worker.wait(&control).unwrap().unwrap();
                *ctx.frame_mut() = frame_b.clone();
                ctx.complete(Stop::Boundary(ExitKind::Syscall), &control)
                    .unwrap();
                // 留在亲和自旋，等待主线程 suspend() 迫使其安全脱绑并释放 ExecutionPermit。
                assert!(worker.wait(&control).unwrap().is_none());
            });

            peer.wait_doorbell(6, DOORBELL_DONE_SYSCALL_AFFINE);
            // 若亲和自旋不响应 suspend()，此处的 suspend() 会死锁。
            let suspension = control.suspend(|| Ok(())).unwrap();
            assert_eq!(
                peer.tc_word(6, CONTEXT_SLOT_DOORBELL_OFFSET)
                    .load(Ordering::Acquire)
                    & DOORBELL_STATE_MASK,
                DOORBELL_DONE_SYSCALL_DETACHED
            );
            assert_eq!(
                peer.tc_word(6, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET)
                    .load(Ordering::Acquire),
                0
            );
            assert_eq!(
                peer.tc_word(6, CONTEXT_SLOT_OWNER_TID_OFFSET)
                    .load(Ordering::Acquire),
                INVALID_THREAD_ID
            );
            control.request_stop().unwrap();
            suspension.resume().unwrap();
            while !worker0.is_finished() {
                queue.wake_for_shutdown().unwrap();
                thread::yield_now();
            }
            worker0.join().unwrap();
        });

        // 跨线程迁移验证：LastOwnerTID == 0，Flags == 0，但由 Thread 1 认领必须重载 FPState。
        let control2 = RunControl::default();
        peer.tc_word(6, CONTEXT_SLOT_FLAGS_OFFSET)
            .store(0, Ordering::Relaxed);
        peer.tc_word(6, CONTEXT_SLOT_DOORBELL_OFFSET)
            .store(DOORBELL_RUN_QUEUED, Ordering::Release);
        peer.enqueue(6);
        let mut worker1 = fixture.thread(&queue, 1);
        let ctx1 = worker1.wait(&control2).unwrap().unwrap();
        assert_eq!(ctx1.frame(), &frame_b);
        ctx1.complete(Stop::Boundary(ExitKind::Syscall), &control2)
            .unwrap();
        // 清理 worker1 的 affine 槽（request_stop 触发脱绑）。
        control2.request_stop().unwrap();
        drop(worker1);

        // collect_epoch 验证：即使同一线程 (id=1) 且 LastOwnerTID==1、Flags==0，
        // 经历 request_collect() 后也必须重载共享槽 FPState。
        let control3 = RunControl::default();
        let mut worker_same = fixture.thread(&queue, 1);
        peer.seed_with_flags(6, &frame_a, FLAG_FP_DIRTY);
        peer.enqueue(6);
        let ctx = worker_same.wait(&control3).unwrap().unwrap();
        assert_eq!(ctx.frame(), &frame_a);
        // 停用 fast path 让它立刻脱绑并写 LastOwnerTID = 1。
        peer.word(DISPATCH_QUEUE_FAST_PATH_DISABLED_OFFSET)
            .store(1, Ordering::Release);
        ctx.complete(Stop::Boundary(ExitKind::Syscall), &control3)
            .unwrap();

        peer.write_frame(6, &frame_b);
        peer.tc_word(6, CONTEXT_SLOT_FLAGS_OFFSET)
            .store(0, Ordering::Relaxed);
        peer.tc_word(6, CONTEXT_SLOT_DOORBELL_OFFSET)
            .store(DOORBELL_RUN_QUEUED, Ordering::Release);
        control3.request_collect();
        peer.enqueue(6);
        let ctx = worker_same.wait(&control3).unwrap().unwrap();
        assert_eq!(ctx.frame(), &frame_b);
        ctx.complete(Stop::Boundary(ExitKind::Syscall), &control3)
            .unwrap();
    }
    drop(fixture);
    Fixture::complete();
}
