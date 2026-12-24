use super::*;

#[test]
fn instruction_cache_boundary_reenters_changed_code_and_keeps_unchanged_sources() {
    if Fixture::child(
        "coherence::instruction_cache_boundary_reenters_changed_code_and_keeps_unchanged_sources",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let input = Fixture::frame(SECOND);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut primed = input.clone();
    primed.gpr[1] = input.gpr[0] + 9;
    primed.gpr[2] = input.tls[0];
    primed.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), primed);

    // 原产物已执行过。沿真实 guest 页修改指令，DC/IC 以 guest 地址
    // 操作真实投影；随后必须从修改后的第二块继续，而不是重跑维护前缀。
    const ALIAS: u64 = 0xb000;
    fixture.map(ALIAS, PAGE, RW, 11, 0, false);
    fixture.memory.words(
        CODE_FILE,
        &[
            0x9100_0400, // add x0,x0,#1
            0xb900_0211, // str w17,[x16] (RW alias of SECOND)
            0xd50b_7b30, // dc cvau,x16
            0xd503_3b9f, // dsb ish
            0xd50b_7530, // ic ivau,x16
            0xd503_3b9f, // dsb ish
            0xd503_3fdf, // isb
            0x1400_0ff9, // b SECOND (from FIRST+28)
        ],
    );
    let mut input = Fixture::frame(FIRST);
    input.gpr[16] = ALIAS;
    input.gpr[17] = 0x9100_0c21; // add x1,x1,#3
    let mut expected = input.clone();
    expected.gpr[0] += 1;
    expected.gpr[1] += 3;
    expected.gpr[2] = input.tls[0];
    expected.pc = SECOND + 12;
    for _ in 0..3 {
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            DOORBELL_DONE_SYSCALL_DETACHED
        );
        assert_eq!(fixture.read_frame(), expected);
    }
    // 没有任何已编译 owner 的正常数据页同样可以执行 IC；不能把地址
    // 当作取指，或无条件清空全部代码。输入现场和已有产物仍须保留。
    input.gpr[16] = DATA;
    expected.gpr[16] = DATA;
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(fixture.read_frame(), expected);
    eprintln!(
        "Hosted: guest RW/RX alias store and IC, repeated unchanged IC, ownerless data IC, DSB/ISB, cross-source branch and complete Frame"
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

#[test]
fn full_guest_unmap_flushes_code_and_allows_reusing_the_executor() {
    if Fixture::child("coherence::full_guest_unmap_flushes_code_and_allows_reusing_the_executor") {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let input = Fixture::frame(FIRST);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut primed = input.clone();
    primed.gpr[0] += 7;
    primed.gpr[1] = primed.gpr[0] + 9;
    primed.gpr[2] = input.tls[0];
    primed.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), primed);

    // 模拟上游 subprocess.Release() 归还空闲 executor 前的整窗 munmap(0, stubStart)。
    assert_eq!(fixture.request(libc::SYS_munmap, [0, STUB, 0, 0, 0, 0]), 0);

    // 同一 executor 复用：映射新代码并确认执行线程经 collect 唤醒后仍正常执行。
    fixture
        .extra
        .words(0, &[0x9100_0c01, 0xd53b_d042, 0xd400_0001]); // add x1,x0,#3; mrs x2,tpidr_el0; svc
    fixture.map(FIRST, PAGE, RX, 3, CODE_FILE, false);
    fixture.map(SECOND, PAGE, RX, 11, 0, false);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut reused = input.clone();
    reused.gpr[0] += 7;
    reused.gpr[1] = reused.gpr[0] + 3;
    reused.gpr[2] = input.tls[0];
    reused.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), reused);

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

struct FoldedGuest {
    backing: OwnedFd,
}

impl FoldedGuest {
    const IMAGE: u64 = 0x10000;
    const CALLER: u64 = 0x11000;
    const K: u64 = 0x12000;
    const F1: u64 = 0x13000;
    const F2: u64 = 0x14000;
    const STATE: u64 = 0x15000;
    /// 距 K 36 KiB，超过 MAX_SOURCE_BYTES，只能靠读取页核对失效。
    const SLOT: u64 = 0x1b000;
    const VIEW: u64 = Self::STATE + 0x500;

    fn map(fixture: &Fixture) -> Self {
        use crate::bootstrap::DescriptorKind;
        use asl_abi_shim::{
            EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, ExecutionConfig,
            ExecutionFloatingPoint, ExecutionSegments, ExecutionStateView,
        };
        use zerocopy::IntoBytes;

        let image =
            rustix::fs::memfd_create(c"shim-test-exec", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            nan_mode: 1,
            round_mode: 1,
            bridge_cache: 0,
            ..ExecutionConfig::default()
        };
        rustix::io::pwrite(&image, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();

        let backing =
            rustix::fs::memfd_create(c"shim-test-x64", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&backing, 6 * PAGE).unwrap();
        // CALLER: bl IMAGE; mov x1, x19; mov x2, x20; mov x8, #SYS_read; svc #0
        let caller_words = [
            0x97ff_fc00u32,
            0xaa13_03e1,
            0xaa14_03e2,
            0xd280_0008 | ((libc::SYS_read as u32) << 5),
            0xd400_0001,
        ];
        let caller_bytes: Vec<u8> = caller_words
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        rustix::io::pwrite(&backing, &caller_bytes, 0).unwrap();
        // K: jmp [rip + (SLOT - (K + 6))]
        let disp = (Self::SLOT - (Self::K + 6)) as u32;
        let mut jmp = [0xff, 0x25, 0, 0, 0, 0];
        jmp[2..6].copy_from_slice(&disp.to_le_bytes());
        rustix::io::pwrite(&backing, &jmp, PAGE).unwrap();
        rustix::io::pwrite(&backing, &[0xb8, 11, 0, 0, 0, 0x0f, 0x05], 2 * PAGE).unwrap();
        rustix::io::pwrite(&backing, &[0xb8, 22, 0, 0, 0, 0x0f, 0x05], 3 * PAGE).unwrap();
        let view = ExecutionStateView {
            registers: Self::STATE,
            segments: Self::STATE + 0x300,
            floating_point: Self::STATE + 0x400,
            flags: 0,
            doorbell: 0,
        };
        rustix::io::pwrite(
            &backing,
            ExecutionSegments::default().as_bytes(),
            4 * PAGE + 0x300,
        )
        .unwrap();
        rustix::io::pwrite(
            &backing,
            ExecutionFloatingPoint::default().as_bytes(),
            4 * PAGE + 0x400,
        )
        .unwrap();
        rustix::io::pwrite(&backing, view.as_bytes(), 4 * PAGE + 0x500).unwrap();
        rustix::io::pwrite(&backing, &Self::F1.to_le_bytes(), 5 * PAGE).unwrap();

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
        fixture.map(Self::K, PAGE, RX, 13, PAGE, false);
        fixture.map(Self::F1, PAGE, RX, 13, 2 * PAGE, false);
        fixture.map(Self::F2, PAGE, RX, 13, 3 * PAGE, false);
        fixture.map(Self::STATE, PAGE, RW, 13, 4 * PAGE, false);
        fixture.map(Self::SLOT, PAGE, RW, 13, 5 * PAGE, false);
        Self { backing }
    }

    fn set_rip(&self, rip: u64) {
        use zerocopy::IntoBytes;
        let regs = asl_abi_shim::ExecutionRegisters {
            pc: rip,
            ..asl_abi_shim::ExecutionRegisters::default()
        };
        rustix::io::pwrite(&self.backing, regs.as_bytes(), 4 * PAGE).unwrap();
    }

    fn read_rax(&self) -> u64 {
        use zerocopy::FromBytes;
        let mut bytes = [0u8; size_of::<asl_abi_shim::ExecutionRegisters>()];
        assert_eq!(
            rustix::io::pread(&self.backing, &mut bytes, 4 * PAGE).unwrap(),
            bytes.len()
        );
        asl_abi_shim::ExecutionRegisters::read_from_bytes(&bytes)
            .unwrap()
            .gpr[0]
    }

    fn write_slot(&self, target: u64) {
        rustix::io::pwrite(&self.backing, &target.to_le_bytes(), 5 * PAGE).unwrap();
    }
}

#[test]
fn sentry_write_invalidation_waits_for_the_issuing_context_across_interleaved_contexts() {
    let name = format!(
        "{}::sentry_write_invalidation_waits_for_the_issuing_context_across_interleaved_contexts",
        module_path!().split_once("::hosted::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    const CID_A: u32 = CID;
    const CID_B: u32 = CID + 1;

    let mut fixture = Fixture::new(CAPACITY);
    let guest = FoldedGuest::map(&fixture);
    let tid = fixture.start();

    // 1. CID_A 预热 K（折叠 SLOT=F1），以 SYS_read 交回 Sentry；此时 Sentry 尚未写入 SLOT。
    guest.set_rip(FoldedGuest::K);
    let mut frame_a = Fixture::frame(FoldedGuest::CALLER);
    frame_a.gpr[0] = FoldedGuest::VIEW;
    frame_a.gpr[19] = FoldedGuest::SLOT;
    frame_a.gpr[20] = 8;
    fixture.enqueue_cid(CID_A, &frame_a, false);
    assert_eq!(
        fixture.completed_cid(CID_A, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(guest.read_rax(), 11);

    // 2. 同一执行线程先运行 CID_B（以 SYS_getpid 交回）：不得提前消耗 CID_A 的代写核对。
    let frame_b = Fixture::frame(FIRST);
    fixture.enqueue_cid(CID_B, &frame_b, false);
    assert_eq!(
        fixture.completed_cid(CID_B, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );

    // 3. Sentry 完成 CID_A 的 read，经自己的映射把 SLOT 改写为 F2，再恢复 CID_A。
    guest.write_slot(FoldedGuest::F2);
    guest.set_rip(FoldedGuest::K);
    fixture.enqueue_cid(CID_A, &frame_a, false);
    assert_eq!(
        fixture.completed_cid(CID_A, Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(guest.read_rax(), 22);

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
