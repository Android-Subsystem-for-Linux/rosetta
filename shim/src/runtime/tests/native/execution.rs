//! 执行映像入口的原生切换：A64 以普通调用进入 x64，x64 SYSCALL 在同一原生调用内
//! 回到调用方；相同字节的普通源码没有入口身份。
use super::*;
use crate::execution::ExecutionBinding;
use shim_abi::{
    EXECUTION_ENTER, EXECUTION_ISA_X64, EXECUTION_RETURN, ExecutionConfig, ExecutionExit,
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use zerocopy::{FromBytes, IntoBytes};

mod bridge;

/// 执行映像：偏移 0 是 enter，偏移 4 是 bridge 返回点。
const IMAGE: u64 = REMOTE;
/// 可写的公开状态页。
const STATE: u64 = 0x8000;
const REGISTERS: u64 = STATE;
const SEGMENTS: u64 = STATE + 0x300;
const FLOATING: u64 = STATE + 0x400;
const VIEW: u64 = STATE + 0x500;
// ADD RAX,1；SYSCALL。
const X64_CODE: [u8; 6] = [0x48, 0x83, 0xc0, 0x01, 0x0f, 0x05];

struct Call;

impl Call {
    fn binding(offset: usize, bridge_cache: u64) -> ExecutionBinding {
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            nan_mode: 1,
            round_mode: 1,
            bridge_cache,
        };
        ExecutionBinding::at(IMAGE, offset as u64, config).unwrap()
    }

    fn publish_entry(fixture: &mut Fixture, offset: usize, bridge_cache: u64) -> Arc<Executable> {
        let pc = IMAGE + offset as u64;
        let previous = fixture.tables.get(Isa::A64, pc);
        if previous != 0 {
            fixture.arena.withdraw(Isa::A64, pc, previous);
        }
        fixture.publish_source(
            Source::for_execution_entry(pc, Self::binding(offset, bridge_cache)).unwrap(),
        )
    }

    fn writable(fixture: &mut Fixture, start: u64, length: u64) {
        // SAFETY: 尚无执行者；夹具独占该范围，文件覆盖完整映射。
        unsafe {
            fixture.space.map([
                start,
                length,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                7,
                start,
            ])
        }
        .unwrap();
    }

    fn write(fixture: &Fixture, address: u64, bytes: &[u8]) {
        assert_eq!(
            rustix::io::pwrite(&fixture.file, bytes, address).unwrap(),
            bytes.len()
        );
    }

    fn read<T: FromBytes>(fixture: &Fixture, address: u64) -> T {
        let mut bytes = vec![0; size_of::<T>()];
        assert_eq!(
            rustix::io::pread(&fixture.file, &mut bytes, address).unwrap(),
            bytes.len()
        );
        T::read_from_bytes(&bytes).unwrap()
    }

    /// 布置状态页与 enter 入口；x64 从 CALLEE 开始。
    fn prepare(fixture: &mut Fixture, registers: &ExecutionRegisters) -> Arc<Executable> {
        Self::writable(fixture, STATE, PAGE);
        let view = ExecutionStateView {
            registers: REGISTERS,
            segments: SEGMENTS,
            floating_point: FLOATING,
        };
        Self::write(fixture, REGISTERS, registers.as_bytes());
        Self::write(fixture, SEGMENTS, ExecutionSegments::default().as_bytes());
        Self::write(
            fixture,
            FLOATING,
            ExecutionFloatingPoint::default().as_bytes(),
        );
        Self::write(fixture, VIEW, view.as_bytes());
        Self::publish_entry(fixture, EXECUTION_ENTER, 0)
    }

    fn registers(rax: u64) -> ExecutionRegisters {
        let mut registers = ExecutionRegisters {
            pc: CALLEE,
            ..ExecutionRegisters::default()
        };
        registers.gpr[0] = rax;
        registers
    }

    /// 直接调用 enter 的 A64 现场：LR 指向 LAST 的 BRK。
    fn caller(fixture: &mut Fixture) -> Frame {
        fixture.publish(LAST, &[0xd420_0000]);
        let mut input = fixture.input(IMAGE);
        input.gpr[0] = VIEW;
        input.gpr[30] = LAST;
        input.window_size = fixture.space.capacity().unwrap();
        input
    }
}

#[test]
fn entry_switches_repeatedly_without_leaving_native_code() {
    let name = format!(
        "{}::entry_switches_repeatedly_without_leaving_native_code",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    // 轮数可由外部采样调整；测试本身不计时。
    let rounds = std::env::var("SHIM_SWITCH_ROUNDS")
        .map(|value| {
            value
                .parse::<u64>()
                .expect("SHIM_SWITCH_ROUNDS is an integer")
        })
        .unwrap_or(64);
    assert!(rounds > 0);
    let mut fixture = Fixture::new();
    Call::prepare(&mut fixture, &Call::registers(0));
    fixture.publish_x64(CALLEE, &X64_CODE);
    fixture.publish_x64(CALLEE + X64_CODE.len() as u64, &[0xeb, 0xf8]); // JMP CALLEE.
    let caller = fixture.switch_loop(IMAGE);
    let mut input = fixture.input(CALLER);
    input.window_size = CAPACITY as u64;
    input.gpr[19] = rounds;
    input.gpr[20] = VIEW;
    let mut actual = input.clone();
    // 任一切换回到 Rust 都会以 Boundary 返回，到不了循环末尾的 BRK。
    let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
        panic!("the switch loop must reach its final BRK: {actual:?}")
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!((actual.isa(), actual.pc), (Isa::A64, Fixture::SWITCH_STOP));
    assert_eq!(actual.sp, input.sp);
    assert_eq!(actual.gpr[0], ExecutionExit::Syscall as u64);
    assert_eq!(actual.gpr[19], 0);
    assert_eq!(actual.gpr[20..30], input.gpr[20..30]);
    assert_eq!(actual.gpr[18], input.gpr[18]);
    assert_eq!((actual.fpcr, actual.fpsr), (input.fpcr, input.fpsr));
    for (actual, expected) in actual.q[8..16].iter().zip(&input.q[8..16]) {
        assert_eq!(&actual[..8], &expected[..8]);
    }
    let registers: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    assert_eq!(registers.gpr[0], rounds);
    assert_eq!(registers.pc, CALLEE + X64_CODE.len() as u64);
    assert_eq!(registers.gpr[1], registers.pc, "SYSCALL saves RIP in RCX");
    assert_eq!(
        registers.gpr[11], registers.flags,
        "SYSCALL saves RFLAGS in R11"
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn entry_round_trip_keeps_every_architectural_field() {
    let name = format!(
        "{}::entry_round_trip_keeps_every_architectural_field",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut registers = Call::registers(41);
    registers.gpr[2..].copy_from_slice(&std::array::from_fn::<_, 14, _>(|index| {
        0x102 + index as u64
    }));
    registers.vectors = std::array::from_fn(|index| [index as u8 + 1; 16]);
    let entry = Call::prepare(&mut fixture, &registers);
    let segments = ExecutionSegments {
        fs: 0x1110,
        gs: 0x2220,
    };
    let floating = ExecutionFloatingPoint {
        ip: 0x1234,
        dp: 0x5678,
        selectors: 0x002b_0033,
        values: std::array::from_fn(|index| [index as u8 + 1; 16]),
        ..ExecutionFloatingPoint::default()
    };
    Call::write(&fixture, SEGMENTS, segments.as_bytes());
    Call::write(&fixture, FLOATING, floating.as_bytes());
    fixture.publish_x64(CALLEE, &X64_CODE);
    let mut state = Call::caller(&mut fixture);
    let Stop::Fault(fault) = fixture.execute(&entry, &mut state) else {
        panic!("the entry must return to the caller's BRK: {state:?}")
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!(state.pc, LAST);
    registers.gpr[0] = 42;
    registers.pc = CALLEE + X64_CODE.len() as u64;
    registers.gpr[1] = registers.pc;
    registers.gpr[11] = registers.flags;
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, REGISTERS),
        registers
    );
    assert_eq!(
        Call::read::<ExecutionSegments>(&fixture, SEGMENTS),
        segments
    );
    assert_eq!(
        Call::read::<ExecutionFloatingPoint>(&fixture, FLOATING),
        floating
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn entry_copy_fault_keeps_the_call_retryable() {
    let name = format!(
        "{}::entry_copy_fault_keeps_the_call_retryable",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut registers = Call::registers(41);
    registers.vectors.fill([0x51; 16]);
    let entry = Call::prepare(&mut fixture, &registers);
    let fault_page = STATE + PAGE;
    let cross_page = fault_page - 352;
    Call::write(&fixture, cross_page, registers.as_bytes());
    let view = ExecutionStateView {
        registers: cross_page,
        segments: SEGMENTS,
        floating_point: FLOATING,
    };
    Call::write(&fixture, VIEW, view.as_bytes());
    // SAFETY: 此页属于当前夹具，改变权限时没有运行中的执行者。
    unsafe { fixture.space.protect(fault_page, PAGE, libc::PROT_NONE) }.unwrap();
    fixture.publish_x64(CALLEE, &X64_CODE);
    let mut state = Call::caller(&mut fixture);
    state.q[8..16].fill([0x92; 16]);
    for _ in 0..2 {
        assert_eq!(
            fixture.execute(&entry, &mut state),
            Stop::Boundary(ExitKind::ExecutionEnter),
        );
        assert_eq!(
            (state.isa(), state.pc, state.gpr[0]),
            (Isa::A64, IMAGE, VIEW)
        );
        assert_eq!(state.execution.state.registers, 0);
        assert!(state.q[8..16].iter().all(|q| q[..8] == [0x92; 8]));
    }
    Call::writable(&mut fixture, fault_page, PAGE);
    let Stop::Fault(fault) = fixture.execute(&entry, &mut state) else {
        panic!("the retried call must reach the caller's BRK");
    };
    assert_eq!((fault.signal(), state.pc), (libc::SIGTRAP, LAST));
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, cross_page).gpr[0],
        42
    );
    drop(fixture);
    Fixture::complete();
}

/// gate 提交前被打断的入口必须从入口本身重试，不能按 LR 跳过这次调用。
#[test]
fn every_reachable_entry_word_retries_the_uncommitted_call() {
    let name = format!(
        "{}::every_reachable_entry_word_retries_the_uncommitted_call",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let registers = Call::registers(41);
    let entry = Call::prepare(&mut fixture, &registers);
    let _ = entry;
    let artifact = Compiler::compile(
        Source::for_execution_entry(
            IMAGE + EXECUTION_ENTER as u64,
            Call::binding(EXECUTION_ENTER, 0),
        )
        .unwrap(),
        target(),
    )
    .unwrap();
    // 越过 gate 的运行回到调用方的 BRK，原生 PC 不在被替换的字上。
    fixture.publish_x64(CALLEE, &X64_CODE);
    let input = Call::caller(&mut fixture);
    let mut captured = 0;
    for offset in (0..artifact.code().len()).step_by(4) {
        // 完成的往返会写回状态；每次从同一现场开始。
        Call::write(&fixture, REGISTERS, registers.as_bytes());
        let trapped = fixture.install(artifact.with_trap(offset));
        let mut actual = input.clone();
        let stop = fixture.execute(&trapped, &mut actual);
        let Stop::Fault(fault) = stop else {
            panic!(
                "entry word {offset} did not trap: {stop:?} isa={:?} pc={:#x}",
                actual.isa(),
                actual.pc
            )
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        if fault.native_pc != Some(trapped.code_address() + offset as u64) {
            continue;
        }
        assert_eq!(
            (actual.isa(), actual.pc),
            (Isa::A64, IMAGE),
            "entry word {offset}"
        );
        assert_eq!(actual.sp, input.sp);
        assert_eq!(actual.gpr, input.gpr);
        assert_eq!(actual.q, input.q);
        assert_eq!(actual.tls, input.tls);
        captured += 1;
    }
    assert!(captured > 0);
    eprintln!("execution entry BRK: captured={captured}");
    drop(fixture);
    Fixture::complete();
}

/// x64 目标未准入时切换后的现场交回 Rust，由 Hosted 编译后继续。
#[test]
fn unadmitted_x64_target_returns_the_switched_frame_to_rust() {
    let name = format!(
        "{}::unadmitted_x64_target_returns_the_switched_frame_to_rust",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let entry = Call::prepare(&mut fixture, &Call::registers(7));
    let mut actual = Call::caller(&mut fixture);
    assert_eq!(
        fixture.execute(&entry, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        (actual.isa(), actual.pc, actual.gpr[0]),
        (Isa::X64, CALLEE, 7)
    );
    assert_eq!(actual.execution.resume.pc, LAST);
    assert_eq!(actual.execution.state.registers, REGISTERS);
    assert_eq!(
        actual.execution.return_address,
        IMAGE + EXECUTION_RETURN as u64
    );
    drop(fixture);
    Fixture::complete();
}
