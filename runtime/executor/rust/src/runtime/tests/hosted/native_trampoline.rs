//! 14 字节快进跳板端到端 Hosted 验收：
//! - 首次执行命中 `native_code_bitmap`，跳过 `[rsp+0x20]` 写入直达 `ExecutionExit::NativeTarget`；
//! - 客体对 14 字节跳板内部热补丁写入（触发 `watch_code` 写故障）后，旧折叠产物自动失效重编，
//!   随后执行修改后的新指令流（不再返回陈旧 `NativeTarget`）。
use super::*;
use crate::bootstrap::DescriptorKind;
use asl_abi_shim::{
    EXECUTION_CONFIG, EXECUTION_ENTER_PACKED, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64,
    EXECUTION_VIEW_ZERO_X87, EXECUTION_VIEW_ZERO_YMM, ExecutionConfig, ExecutionExit,
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use zerocopy::{FromBytes, IntoBytes};

const RWX: i32 = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
const IMAGE: u64 = 0x10000;
const CALLER: u64 = 0x14000;
const PATCHER: u64 = 0x14040;
const X64_CODE: u64 = 0x15000;
const STATE: u64 = 0x16000;
const STACK: u64 = 0x17000;
const BITMAP: u64 = 0x18000;
const NATIVE_TARGET: u64 = 0x20000;
const VIEW: u64 = STATE + 0x500;
const X64_STACK: u64 = STACK + 0x800;
const STACK_CANARY: u64 = 0x1313_1313_1313_1313;
const PROBE_RAX: u64 = 0xaaaa_bbbb_cccc_dddd;
const PROBE_RBX: u64 = 0xdead_b000;

fn make_ff_bytes(entry_pc: u64, target_pc: u64) -> [u8; 14] {
    let rel = i32::try_from(i128::from(target_pc) - i128::from(entry_pc + 14)).unwrap();
    let mut bytes = [
        0x48, 0x8b, 0xc4, 0x48, 0x89, 0x58, 0x20, 0x55, 0x5d, 0xe9, 0, 0, 0, 0,
    ];
    bytes[10..14].copy_from_slice(&rel.to_le_bytes());
    bytes
}

fn write_trampoline_backing(backing: &OwnedFd) {
    // CALLER (0x14000): blr x16; mov x8, #SYS_getpid; svc #0
    let caller_bytes: Vec<u8> = [
        0xd63f_0200u32,
        0xd280_0008 | ((libc::SYS_getpid as u32) << 5),
        0xd400_0001,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    rustix::io::pwrite(backing, &caller_bytes, 0).unwrap();

    // PATCHER (0x14040): str w1, [x0]; strb w2, [x0, #4]; mov x8, #SYS_getpid; svc #0
    let patcher_bytes: Vec<u8> = [
        0xb900_0001u32,
        0x3900_1002u32,
        0xd280_0008 | ((libc::SYS_getpid as u32) << 5),
        0xd400_0001,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    rustix::io::pwrite(backing, &patcher_bytes, 0x40).unwrap();

    rustix::io::pwrite(backing, &make_ff_bytes(X64_CODE, NATIVE_TARGET), PAGE).unwrap();
    rustix::io::pwrite(backing, ExecutionRegisters::default().as_bytes(), 2 * PAGE).unwrap();
    rustix::io::pwrite(
        backing,
        ExecutionSegments::default().as_bytes(),
        2 * PAGE + 0x300,
    )
    .unwrap();
    rustix::io::pwrite(
        backing,
        ExecutionFloatingPoint::default().as_bytes(),
        2 * PAGE + 0x400,
    )
    .unwrap();
    let view = ExecutionStateView {
        registers: STATE,
        segments: STATE + 0x300,
        floating_point: STATE + 0x400,
        flags: EXECUTION_VIEW_ZERO_YMM | EXECUTION_VIEW_ZERO_X87,
        doorbell: 0,
    };
    rustix::io::pwrite(backing, view.as_bytes(), 2 * PAGE + 0x500).unwrap();
    rustix::io::pwrite(backing, &STACK_CANARY.to_le_bytes(), 3 * PAGE + 0x820).unwrap();
    let bit = 1u8 << ((NATIVE_TARGET >> 12) & 7);
    rustix::io::pwrite(backing, &[bit], 4 * PAGE + (NATIVE_TARGET >> 15)).unwrap();
}

fn setup_trampoline_guest(fixture: &Fixture) -> OwnedFd {
    let image = rustix::fs::memfd_create(
        c"shim-test-trampoline-exec",
        rustix::fs::MemfdFlags::CLOEXEC,
    )
    .unwrap();
    rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: BITMAP,
        native_code_va_limit: CAPACITY,
        ..ExecutionConfig::default()
    };
    rustix::io::pwrite(&image, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();

    let backing =
        rustix::fs::memfd_create(c"shim-test-trampoline-x64", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
    rustix::fs::ftruncate(&backing, 5 * PAGE).unwrap();
    write_trampoline_backing(&backing);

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
    fixture.map(X64_CODE, PAGE, RWX, 13, PAGE, false);
    fixture.map(STATE, PAGE, RW, 13, 2 * PAGE, false);
    fixture.map(STACK, PAGE, RW, 13, 3 * PAGE, false);
    fixture.map(BITMAP, PAGE, RW, 13, 4 * PAGE, false);
    backing
}

fn read_u64(backing: &OwnedFd, offset: u64) -> u64 {
    let mut bytes = [0u8; 8];
    rustix::io::pread(backing, &mut bytes, offset).unwrap();
    u64::from_le_bytes(bytes)
}

#[test]
fn fast_forward_trampoline_hotpatch_invalidates_and_recompiles() {
    if Fixture::child(
        "native_trampoline::fast_forward_trampoline_hotpatch_invalidates_and_recompiles",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let backing = setup_trampoline_guest(&fixture);
    let tid = fixture.start();

    let mut enter = Fixture::frame(CALLER);
    enter.sp = STACK + 0xe00;
    enter.gpr[0] = PROBE_RAX;
    enter.gpr[3] = PROBE_RBX;
    enter.gpr[4] = X64_STACK;
    enter.gpr[16] = IMAGE + EXECUTION_ENTER_PACKED as u64;
    enter.gpr[20] = X64_CODE;
    enter.gpr[21] = 0x202;
    enter.gpr[22] = VIEW;

    // 1. 热路径命中 native_code_bitmap：跳过序言，[rsp+0x20] 哨兵与 rax 保持不变。
    fixture.enqueue(&enter, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(5)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let first = fixture.read_frame();
    assert_eq!(
        (first.gpr[19], first.gpr[20], first.gpr[0], first.gpr[3]),
        (
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            PROBE_RAX,
            PROBE_RBX
        )
    );
    assert_eq!(read_u64(&backing, 3 * PAGE + 0x820), STACK_CANARY);

    // 2. 客体热补丁覆盖第 9..14 字节（e9 rel32 -> 90 90 90 0f 05），触发写监视失效重编。
    let mut patch = Fixture::frame(PATCHER);
    patch.sp = STACK + 0xe00;
    patch.gpr[0] = X64_CODE + 9;
    patch.gpr[1] = u64::from(u32::from_le_bytes([0x90, 0x90, 0x90, 0x0f]));
    patch.gpr[2] = 0x05;
    fixture.enqueue(&patch, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(5)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );

    // 3. 重入 X64_CODE：旧折叠产物已失效，执行补丁后的 4 条序言 + 3xNOP + SYSCALL。
    fixture.enqueue(&enter, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(5)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let after = fixture.read_frame();
    assert_eq!(
        (after.gpr[19], after.gpr[0], after.gpr[1]),
        (ExecutionExit::Syscall as u64, X64_STACK, X64_CODE + 14)
    );
    assert_eq!(read_u64(&backing, 3 * PAGE + 0x820), PROBE_RBX);

    let dumped = {
        let mut bytes = vec![0u8; size_of::<ExecutionRegisters>()];
        rustix::io::pread(&backing, &mut bytes, 2 * PAGE).unwrap();
        ExecutionRegisters::read_from_bytes(&bytes).unwrap()
    };
    assert_eq!((dumped.gpr[0], dumped.pc), (X64_STACK, X64_CODE + 14));

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
