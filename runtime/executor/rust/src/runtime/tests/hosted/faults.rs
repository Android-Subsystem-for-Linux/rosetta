use super::*;
use linux_raw_sys::general as linux;

#[test]
fn truncated_exec_backing_returns_real_sigbus_and_virtual_fetch_faults_keep_the_frame() {
    if Fixture::child(
        "faults::truncated_exec_backing_returns_real_sigbus_and_virtual_fetch_faults_keep_the_frame",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let truncated = 0xb000;
    let unmapped = 0xd000;
    let no_execute = 0xf000;
    fixture.map(truncated, PAGE, RX, 11, 0, false);
    fixture.map(no_execute, PAGE, libc::PROT_READ, 3, CODE_FILE, false);
    // 真实 TC.Interrupt 在发布前已存在，不能先把尚未执行的取码错误回交。
    let interrupted = Fixture::frame(unmapped);
    fixture.enqueue(&interrupted, true);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_FAULT_DETACHED
    );
    assert_eq!(
        fixture.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
        libc::SIGCHLD
    );
    assert_eq!(
        fixture
            .tc_word(CONTEXT_SLOT_INTERRUPT_OFFSET)
            .load(Ordering::Acquire),
        0
    );
    assert_eq!(fixture.read_frame(), interrupted);
    // 截短的是外部真实 backing；其 EXEC VMA 仍存在。Sentry 自己不再读 extra alias。
    rustix::fs::ftruncate(&fixture.extra.fd, 0).unwrap();
    for (pc, signal, code, fsc) in [
        (truncated, libc::SIGBUS, linux::BUS_ADRERR as i32, None),
        (
            truncated + 128,
            libc::SIGBUS,
            linux::BUS_ADRERR as i32,
            None,
        ),
        (
            unmapped,
            libc::SIGSEGV,
            linux::SEGV_MAPERR as i32,
            Some(0x7u64),
        ),
        (
            no_execute,
            libc::SIGSEGV,
            linux::SEGV_ACCERR as i32,
            Some(0xfu64),
        ),
    ] {
        let input = Fixture::frame(pc);
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            DOORBELL_DONE_FAULT_DETACHED
        );
        assert_eq!(
            fixture.read_frame(),
            input,
            "fetch at {pc:#x} cannot overwrite the real guest Frame with the temporary reader Frame"
        );
        assert_eq!(
            fixture.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
            signal
        );
        assert_eq!(
            fixture.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_CODE_OFFSET),
            code
        );
        assert_eq!(
            fixture.tc_read::<u64>(CONTEXT_SLOT_SIGNAL_INFO_FIELDS_OFFSET),
            pc
        );
        if let Some(fsc) = fsc {
            let syndrome = fixture.tc_read::<u64>(CONTEXT_SLOT_SIG_ERROR_OFFSET);
            assert_eq!(
                (syndrome >> 26) & 0x3f,
                0x20,
                "virtual lower-EL instruction abort"
            );
            assert_eq!(syndrome & 0x3f, fsc);
        }
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted: real truncated EXEC backing -> SIGBUS/BUS_ADRERR at page start and later entry; absent/non-EXEC -> virtual IABT; four full guest Frames unchanged; actual close/join"
    );
    Fixture::complete();
}

#[test]
fn execution_park_handles_watched_stack_record_without_killing_executor() {
    use crate::bootstrap::DescriptorKind;
    use asl_abi_shim::{
        EXECUTION_BRIDGE_SLOTS, EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64,
        ExecutionBridge, ExecutionBridgeCache, ExecutionConfig, ExecutionFloatingPoint,
        ExecutionRegisters, ExecutionSegments, ExecutionStateView,
    };
    use zerocopy::IntoBytes;

    if Fixture::child(
        "faults::execution_park_handles_watched_stack_record_without_killing_executor",
    ) {
        return;
    }

    const IMAGE: u64 = 0x10000;
    const CALLER: u64 = 0x14000;
    const X64_CODE: u64 = 0x15000;
    const X64_CODE_FAULT: u64 = 0x15010;
    const STATE: u64 = 0x16000;
    const STACK: u64 = 0x17000;
    const BRIDGE: u64 = 0x18000;
    const CACHE: u64 = 0x20000;
    const CACHE_BYTES: u64 = size_of::<ExecutionBridgeCache>() as u64;
    const VIEW: u64 = STATE + 0x500;

    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();

    let image =
        rustix::fs::memfd_create(c"shim-test-park-exec", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        bridge_cache: CACHE,
        ..ExecutionConfig::default()
    };
    rustix::io::pwrite(&image, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();

    let backing =
        rustix::fs::memfd_create(c"shim-test-park-backing", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
    rustix::fs::ftruncate(&backing, 5 * PAGE + CACHE_BYTES).unwrap();
    // CALLER (0x14000): bl IMAGE (0x10000, delta -0x4000)
    rustix::io::pwrite(&backing, &0x97ff_f000_u32.to_le_bytes(), 0).unwrap();
    // X64_CODE (+0x00) 与 X64_CODE_FAULT (+0x10): 各自放 0xcc 命中不同 bridge 槽。
    rustix::io::pwrite(&backing, &[0xcc, 0xc3], PAGE).unwrap();
    rustix::io::pwrite(&backing, &[0xcc, 0xc3], PAGE + 0x10).unwrap();
    // STATE: x64 初始现场与视图
    let mut regs = ExecutionRegisters::default();
    regs.pc = X64_CODE;
    regs.gpr[4] = STACK + 0xe00;
    rustix::io::pwrite(&backing, regs.as_bytes(), 2 * PAGE).unwrap();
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
    let view = ExecutionStateView {
        registers: STATE,
        segments: STATE + 0x300,
        floating_point: STATE + 0x400,
        flags: 0,
        doorbell: 0,
    };
    rustix::io::pwrite(&backing, view.as_bytes(), 2 * PAGE + 0x500).unwrap();
    // STACK (RWX): 0x17000 放一条 `ret`，供 BRIDGE 调用以使 STACK 变为监视页。
    rustix::io::pwrite(&backing, &0xd65f_03c0_u32.to_le_bytes(), 3 * PAGE).unwrap();
    // BRIDGE: 0x18000 (syscall 路径): bl STACK (delta -0x1000); mov x8, #SYS_getpid; svc #0
    //         0x18010 (fault 路径):   bl STACK (delta -0x1010); mov x9, xzr; ldr x9, [x9]
    let bridge_words = [
        0x97ff_fc00_u32,                                // bl 0x17000
        0xd280_0008 | ((libc::SYS_getpid as u32) << 5), // mov x8, #SYS_getpid
        0xd400_0001,                                    // svc #0
        0xd503_201f,                                    // nop (对齐到 +0x10)
        0x97ff_fbfc,                                    // bl 0x17000 (from 0x18010)
        0xaa1f_03e9,                                    // mov x9, xzr
        0xf940_0129,                                    // ldr x9, [x9]
    ];
    let bridge_bytes: Vec<u8> = bridge_words
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    rustix::io::pwrite(&backing, &bridge_bytes, 4 * PAGE).unwrap();

    for (x64_pc, target) in [(X64_CODE, BRIDGE), (X64_CODE_FAULT, BRIDGE + 0x10)] {
        let slot_offset = 5 * PAGE
            + (((x64_pc >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1))
                * size_of::<ExecutionBridge>() as u64);
        let bridge_entry = ExecutionBridge {
            pc: x64_pc,
            target,
            continuation: x64_pc + 1,
            seq: 2,
        };
        rustix::io::pwrite(&backing, bridge_entry.as_bytes(), slot_offset).unwrap();
    }

    let backing_dup = rustix::io::fcntl_dupfd_cloexec(&backing, 0).unwrap();
    fixture.import_files(
        1,
        2,
        vec![
            (3, 12, DescriptorKind::ExecutionImage as i32, image),
            (4, 13, 0, backing_dup),
        ],
    );
    fixture.map(IMAGE, EXECUTION_IMAGE_SIZE as u64, RX, 12, 0, false);
    fixture.map(CALLER, PAGE, RX, 13, 0, false);
    fixture.map(X64_CODE, PAGE, RX, 13, PAGE, false);
    fixture.map(STATE, PAGE, RW, 13, 2 * PAGE, false);
    fixture.map(STACK, PAGE, RW | libc::PROT_EXEC, 13, 3 * PAGE, false);
    fixture.map(BRIDGE, PAGE, RX, 13, 4 * PAGE, false);
    fixture.map(CACHE, CACHE_BYTES, RW, 13, 5 * PAGE, false);

    // 1. complete_syscall -> execution_park 遇到已监视的 stack_record 页：原地解除监视并完成 syscall。
    let mut caller = Fixture::frame(CALLER);
    caller.sp = STACK + 0x800;
    caller.gpr[0] = VIEW;
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(fixture.read_frame().gpr[8], libc::SYS_getpid as u64);

    // 2. complete_fault -> execution_park 遇到已监视的 stack_record 页：解除监视并交付原空指针 SIGSEGV。
    regs.pc = X64_CODE_FAULT;
    rustix::io::pwrite(&backing, regs.as_bytes(), 2 * PAGE).unwrap();
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_FAULT_DETACHED
    );
    assert_eq!(
        fixture.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
        libc::SIGSEGV
    );
    assert_eq!(
        fixture.tc_read::<u64>(CONTEXT_SLOT_SIGNAL_INFO_FIELDS_OFFSET),
        0
    );

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

fn map_unsupported_guest(
    fixture: &Fixture,
    image_va: u64,
    caller_va: u64,
    code_va: u64,
    state_va: u64,
    stack_va: u64,
    view_va: u64,
) -> OwnedFd {
    use crate::bootstrap::DescriptorKind;
    use asl_abi_shim::{
        EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, ExecutionConfig,
        ExecutionFloatingPoint, ExecutionSegments, ExecutionStateView,
    };
    use zerocopy::IntoBytes;

    let image =
        rustix::fs::memfd_create(c"shim-test-unsup-exec", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        ..ExecutionConfig::default()
    };
    rustix::io::pwrite(&image, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();

    let backing =
        rustix::fs::memfd_create(c"shim-test-unsup-backing", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
    rustix::fs::ftruncate(&backing, 4 * PAGE).unwrap();
    // CALLER: bl IMAGE; mov x8, #SYS_getpid; svc #0（将 ExecutionExit 保存在 x0 中交回校验）
    let caller_words = [
        0x97ff_f000_u32,
        0xd280_0008 | ((libc::SYS_getpid as u32) << 5),
        0xd400_0001,
    ];
    let caller_bytes: Vec<u8> = caller_words
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    rustix::io::pwrite(&backing, &caller_bytes, 0).unwrap();
    // X64_CODE: test eax, eax; je +3 (code+7); monitor (code+4); mov eax, 42; syscall
    let x64_code: [u8; 14] = [
        0x85, 0xc0, 0x74, 0x03, 0x0f, 0x01, 0xc8, 0xb8, 42, 0, 0, 0, 0x0f, 0x05,
    ];
    rustix::io::pwrite(&backing, &x64_code, PAGE).unwrap();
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
    let view = ExecutionStateView {
        registers: state_va,
        segments: state_va + 0x300,
        floating_point: state_va + 0x400,
        flags: 0,
        doorbell: 0,
    };
    rustix::io::pwrite(&backing, view.as_bytes(), 2 * PAGE + (view_va - state_va)).unwrap();

    let backing_dup = rustix::io::fcntl_dupfd_cloexec(&backing, 0).unwrap();
    fixture.import_files(
        1,
        2,
        vec![
            (3, 12, DescriptorKind::ExecutionImage as i32, image),
            (4, 13, 0, backing_dup),
        ],
    );
    fixture.map(image_va, EXECUTION_IMAGE_SIZE as u64, RX, 12, 0, false);
    fixture.map(caller_va, PAGE, RX, 13, 0, false);
    fixture.map(code_va, PAGE, RX, 13, PAGE, false);
    fixture.map(state_va, PAGE, RW, 13, 2 * PAGE, false);
    fixture.map(stack_va, PAGE, RW, 13, 3 * PAGE, false);
    backing
}

#[test]
fn x64_unsupported_instruction_returns_execution_exit_without_killing_executor() {
    use asl_abi_shim::{ExecutionExit, ExecutionRegisters};
    use zerocopy::{FromBytes, IntoBytes};

    if Fixture::child(
        "faults::x64_unsupported_instruction_returns_execution_exit_without_killing_executor",
    ) {
        return;
    }

    const IMAGE: u64 = 0x10000;
    const CALLER: u64 = 0x14000;
    const X64_CODE: u64 = 0x15000;
    const STATE: u64 = 0x16000;
    const STACK: u64 = 0x17000;
    const VIEW: u64 = STATE + 0x500;

    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let backing = map_unsupported_guest(&fixture, IMAGE, CALLER, X64_CODE, STATE, STACK, VIEW);

    let mut caller = Fixture::frame(CALLER);
    caller.sp = STACK + 0x800;
    caller.gpr[0] = VIEW;

    // 1. 落入未实现指令 `monitor`：返回 ExecutionExit::Unsupported 且 Executor 保持存活。
    let mut regs = ExecutionRegisters::default();
    regs.pc = X64_CODE;
    regs.gpr[0] = 1;
    regs.gpr[4] = STACK + 0xe00;
    rustix::io::pwrite(&backing, regs.as_bytes(), 2 * PAGE).unwrap();
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(
        fixture.read_frame().gpr[0],
        ExecutionExit::Unsupported as u64
    );
    let mut exported = [0u8; size_of::<ExecutionRegisters>()];
    rustix::io::pread(&backing, &mut exported, 2 * PAGE).unwrap();
    assert_eq!(
        ExecutionRegisters::read_from_bytes(&exported).unwrap().pc,
        X64_CODE + 4
    );

    // 2. 同一 Executor 续跑并跳过 `monitor`：正常返回 ExecutionExit::Syscall 且 eax == 42。
    regs.gpr[0] = 0;
    rustix::io::pwrite(&backing, regs.as_bytes(), 2 * PAGE).unwrap();
    fixture.enqueue(&caller, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(fixture.read_frame().gpr[0], ExecutionExit::Syscall as u64);
    rustix::io::pread(&backing, &mut exported, 2 * PAGE).unwrap();
    assert_eq!(
        ExecutionRegisters::read_from_bytes(&exported).unwrap().gpr[0],
        42
    );

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
