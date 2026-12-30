//! 验证 x86/x64 未实现指令全路径（`compile_source`、`single_step`、`compile_single_step_soft_mmu`）
//! 不再中止 Executor，而是安全退化或返回 `ExitKind::UnsupportedInstruction`，并保留 A64 的错误传播。
use super::*;
use crate::{
    abi::{PROTOCOL_BYTES, STUB_END, STUB_START},
    bootstrap::Bootstrap,
    frontend::DecodeError,
    ir::ExitKind,
    runtime::{
        ExecutionThread, Stop,
        files::Table,
        hosted::state::{Entry, SingleStepArtifact, State},
        memory::AddressSpace,
        protocol::ProtocolRegion,
        signal::NativeOutcome,
    },
    state::Frame,
    target::{A64Features, Target, X64AddressWidth},
};
use std::sync::atomic::AtomicU32;

const PAGE: u64 = AddressSpace::PAGE_SIZE;
const RWX: i32 = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
// x86/x64 特权指令 `MONITOR`：前端明确返回 `DecodeError::Unsupported`。
const X86_MONITOR: [u8; 3] = [0x0f, 0x01, 0xc8];
// A64 `SMC #0`：前端明确返回 `DecodeError::Unsupported`。
const A64_SMC: u32 = 0xd400_0003;
// `AESENC xmm0, xmm1`：无原生 AES 宿主在当前后端返回 `CompileError::Unsupported`，
// 未来改为块内发射边界后仍需在 `aesenc` 处产出 `ExitKind::UnsupportedInstruction`。
const X64_AESENC: [u8; 5] = [0x66, 0x0f, 0x38, 0xdc, 0xc1];

fn test_state(target: Target) -> State {
    let memfd = rustix::fs::memfd_create(c"shim-test-unsupported", rustix::fs::MemfdFlags::CLOEXEC)
        .unwrap();
    rustix::fs::ftruncate(&memfd, PROTOCOL_BYTES).unwrap();
    let files = Arc::new(Table::seeded(1, 1, Arc::new(memfd)).unwrap());
    let mut space =
        AddressSpace::new(8 * PAGE as usize, STUB_START..STUB_END, Arc::clone(&files)).unwrap();
    let resource = files.get(1).unwrap();
    // SAFETY: 测试独占 `space`，协议 memfd 大小已截断为 `PROTOCOL_BYTES`。
    let protocol = unsafe { ProtocolRegion::map(&mut space, 1, 0, &resource, 0) }.unwrap();
    State::new(Bootstrap::default(), space, protocol, files, target, None).unwrap()
}

fn map_code_page(state: &State, page: u64, bytes: &[u8]) {
    let mut space = state.space.lock().unwrap();
    // SAFETY: 测试独占地址空间，尚无运行中的执行线程。
    unsafe {
        space
            .map([
                page,
                PAGE,
                RWX as u64,
                (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
                0,
                0,
            ])
            .unwrap();
        space.write_guest_bytes(page, bytes);
    }
}

fn step_entry(
    state: &State,
    execution: &mut ExecutionThread,
    frame: &mut Frame,
    written: Option<u64>,
) -> Stop {
    let x64_features = AtomicU32::new(0);
    frame.window_size = 8 * PAGE;
    frame.x64_features = (&raw const x64_features) as u64;
    match state
        .entry(execution, frame.pc, frame.isa(), written)
        .unwrap()
    {
        Entry::Event(stop) => stop,
        Entry::Code(code, base, tables) => {
            // SAFETY: 测试独占执行线程与地址空间窗口，`code` 与 `tables` 在本次执行期存活。
            match unsafe {
                execution
                    .execute_hosted(&code, frame, base, Some(&tables), None, false)
                    .unwrap()
            } {
                NativeOutcome::Stop(stop) => stop,
                other => panic!("unexpected native outcome: {other:?}"),
            }
        }
        other => panic!("unexpected entry outcome: {}", entry_kind(&other)),
    }
}

fn entry_kind(entry: &Entry) -> &'static str {
    match entry {
        Entry::Code(..) => "Code",
        Entry::Event(_) => "Event",
        Entry::Retry => "Retry",
        Entry::Full(_) => "Full",
        Entry::WatchSuspend(_) => "WatchSuspend",
        Entry::EvictAliasPool => "EvictAliasPool",
        Entry::EnableAtomicSync => "EnableAtomicSync",
    }
}

fn run_until_boundary(state: &State, execution: &mut ExecutionThread, frame: &mut Frame) -> Stop {
    for _ in 0..16 {
        let stop = step_entry(state, execution, frame, None);
        if !matches!(stop, Stop::Boundary(ExitKind::Fallthrough | ExitKind::Jump)) {
            return stop;
        }
    }
    panic!("x64 test did not reach a terminal stop within 16 steps");
}

#[test]
fn x64_and_x86_decode_unsupported_return_boundary_across_all_three_paths() {
    let mut execution = source_thread();
    let features = A64Features::new(false, false);
    assert!(matches!(
        crate::frontend::decode(Isa::X64, &X86_MONITOR, 0x1000, features),
        Err(DecodeError::Unsupported { isa: Isa::X64, .. })
    ));
    assert!(matches!(
        crate::frontend::decode(Isa::X86, &X86_MONITOR, 0x1000, features),
        Err(DecodeError::Unsupported { isa: Isa::X86, .. })
    ));
    assert!(matches!(
        crate::frontend::decode(Isa::A64, &A64_SMC.to_le_bytes(), 0x2000, features),
        Err(DecodeError::Unsupported { isa: Isa::A64, .. })
    ));

    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let state = test_state(target);
    map_code_page(&state, 0x1000, &X86_MONITOR);
    map_code_page(&state, 0x2000, &A64_SMC.to_le_bytes());

    for isa in [Isa::X64, Isa::X86] {
        let normal = state.entry(&mut execution, 0x1000, isa, None).unwrap();
        assert!(matches!(
            normal,
            Entry::Event(Stop::Boundary(ExitKind::UnsupportedInstruction))
        ));
        let retry = state
            .entry(&mut execution, 0x1000, isa, Some(0x1000))
            .unwrap();
        assert!(matches!(
            retry,
            Entry::Event(Stop::Boundary(ExitKind::UnsupportedInstruction))
        ));
        let soft_mmu = state.compile_single_step_soft_mmu(0x1000, isa).unwrap();
        assert!(matches!(soft_mmu, SingleStepArtifact::Unsupported));
    }

    let a64_err = state
        .entry(&mut execution, 0x2000, Isa::A64, None)
        .err()
        .expect("A64 unsupported instruction must remain an Err");
    assert_eq!(a64_err.kind(), io::ErrorKind::Unsupported);
}

#[test]
fn x64_branch_skipping_decode_unsupported_executes_taken_path_and_reports_fallthrough() {
    let mut execution = source_thread();
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let state = test_state(target);

    // 0x1000: test eax, eax; je +3 (0x1007); monitor; mov eax, 42; syscall
    let mut code = Vec::new();
    code.extend_from_slice(&[0x85, 0xc0]);
    code.extend_from_slice(&[0x74, 0x03]);
    code.extend_from_slice(&X86_MONITOR);
    code.extend_from_slice(&[0xb8, 42, 0, 0, 0]);
    code.extend_from_slice(&[0x0f, 0x05]);
    map_code_page(&state, 0x1000, &code);

    let mut skipped = Frame::new(Isa::X64);
    skipped.pc = 0x1000;
    skipped.gpr[0] = 0;
    assert_eq!(
        run_until_boundary(&state, &mut execution, &mut skipped),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(skipped.gpr[0], 42);

    let mut hit = Frame::new(Isa::X64);
    hit.pc = 0x1000;
    hit.gpr[0] = 1;
    assert_eq!(
        run_until_boundary(&state, &mut execution, &mut hit),
        Stop::Boundary(ExitKind::UnsupportedInstruction)
    );
    assert_eq!(hit.pc, 0x1004);
}

#[test]
fn x64_compile_unsupported_degrades_branch_and_reports_entry_across_all_three_paths() {
    let mut execution = source_thread();
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let state = test_state(target);

    // 0x1000: test eax, eax; je +5 (0x1009); aesenc xmm0, xmm1; mov eax, 77; syscall
    let mut branch_code = Vec::new();
    branch_code.extend_from_slice(&[0x85, 0xc0]);
    branch_code.extend_from_slice(&[0x74, 0x05]);
    branch_code.extend_from_slice(&X64_AESENC);
    branch_code.extend_from_slice(&[0xb8, 77, 0, 0, 0]);
    branch_code.extend_from_slice(&[0x0f, 0x05]);
    map_code_page(&state, 0x1000, &branch_code);
    // 0x2000: 单指令 `aesenc`，用于覆盖 `may_fold == true` 的锁内翻译分支。
    map_code_page(&state, 0x2000, &X64_AESENC);

    // 1. 条件跳过未实现指令：多指令块退化单指令（或块内边界）推进，正常执行到 syscall。
    let mut skipped = Frame::new(Isa::X64);
    skipped.pc = 0x1000;
    skipped.gpr[0] = 0;
    assert_eq!(
        run_until_boundary(&state, &mut execution, &mut skipped),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(skipped.gpr[0], 77);

    // 2. 实际落到 `aesenc`（含多指令入口 0x1004 与单指令折叠分支 0x2000）：均交付 UnsupportedInstruction。
    for target_pc in [0x1004u64, 0x2000u64] {
        let mut hit = Frame::new(Isa::X64);
        hit.pc = if target_pc == 0x1004 {
            0x1000
        } else {
            target_pc
        };
        hit.gpr[0] = 1;
        assert_eq!(
            run_until_boundary(&state, &mut execution, &mut hit),
            Stop::Boundary(ExitKind::UnsupportedInstruction)
        );
        assert_eq!(hit.pc, target_pc);
    }

    // 3. `single_step`（写故障重试路径）与 `compile_single_step_soft_mmu` 均不返回 `Err`。
    let mut retry_frame = Frame::new(Isa::X64);
    retry_frame.pc = 0x1004;
    assert_eq!(
        step_entry(&state, &mut execution, &mut retry_frame, Some(0x1000)),
        Stop::Boundary(ExitKind::UnsupportedInstruction)
    );
    assert_eq!(retry_frame.pc, 0x1004);

    match state
        .compile_single_step_soft_mmu(0x1004, Isa::X64)
        .unwrap()
    {
        SingleStepArtifact::Unsupported => {}
        SingleStepArtifact::Compiled(artifact) => {
            let mut frame = Frame::new(Isa::X64);
            let x64_features = AtomicU32::new(0);
            frame.pc = 0x1004;
            frame.window_size = 8 * PAGE;
            frame.x64_features = (&raw const x64_features) as u64;
            let base = state.space.lock().unwrap().window_base().unwrap();
            // SAFETY: 测试独占单步暂存页、执行线程与地址空间窗口。
            let outcome =
                unsafe { execution.run_single_step(&artifact, &mut frame, base, None) }.unwrap();
            assert!(matches!(
                outcome,
                NativeOutcome::Stop(Stop::Boundary(ExitKind::UnsupportedInstruction))
            ));
            assert_eq!(frame.pc, 0x1004);
        }
        SingleStepArtifact::Fallback => panic!("aesenc must not silently fall back"),
    }
}
