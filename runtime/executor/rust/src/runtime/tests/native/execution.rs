//! 执行映像入口的原生切换：A64 以普通调用进入 x64，x64 SYSCALL 在同一原生调用内
//! 回到调用方；相同字节的普通源码没有入口身份。
use super::*;
use crate::execution::ExecutionBinding;
use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ISA_X64, EXECUTION_RETURN, ExecutionConfig, ExecutionExit,
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use zerocopy::{FromBytes, IntoBytes};

mod bridge;
mod callback;
mod direct;

/// 执行映像：偏移 0 是 enter，偏移 4 是 bridge 返回点。
const IMAGE: u64 = REMOTE;
/// 可写的公开状态页（与 `IMAGE = REMOTE = 0x9400`、`LAST = 0xd600` 在 16 KiB 宿主上分属不同宿主页）。
const STATE: u64 = 0x1_0000;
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
            ..ExecutionConfig::default()
        };
        ExecutionBinding::at(IMAGE, offset as u64, &config).unwrap()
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
        let host_page = fixture.space.host_page_size();
        Self::writable(fixture, STATE, host_page);
        let view = ExecutionStateView {
            registers: REGISTERS,
            segments: SEGMENTS,
            floating_point: FLOATING,
            flags: 0,
            doorbell: 0,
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
        selectors: [0x2b, 0x23, 0x2b, 0x2b, 0x53, 0x63],
        reserved: 0,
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
    let host_page = fixture.space.host_page_size();
    let fault_page = 0x1_8000;
    Call::writable(&mut fixture, fault_page - host_page, host_page);
    let cross_page = fault_page - 352;
    Call::write(&fixture, cross_page, registers.as_bytes());
    let view = ExecutionStateView {
        registers: cross_page,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: 0,
        doorbell: 0,
    };
    Call::write(&fixture, VIEW, view.as_bytes());
    // SAFETY: 此页属于当前夹具，解除映射时没有运行中的执行者。
    unsafe { fixture.space.unmap(fault_page, host_page) }.unwrap();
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
    Call::writable(&mut fixture, fault_page, host_page);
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

/// 纯汇编 `interwork_leave_{syscall,breakpoint}` 内联物化全部 8/16/32/64 位
/// ADD/SUB/AND/OR/XOR 与 INC/DEC（保 CF）延迟标志，不退出原生代码。
#[test]
fn leave_materializes_deferred_flags_without_leaving_native_code() {
    let name = format!(
        "{}::leave_materializes_deferred_flags_without_leaving_native_code",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    struct Case {
        name: &'static str,
        code: &'static [u8],
        rax: u64,
        rdx: u64,
        initial_flags: u64,
        expected_flags: u64,
        exit: ExecutionExit,
    }
    // 统一在每条算术/逻辑指令后紧跟 SYSCALL (0f 05) 或 INT3 (cc)，由纯汇编离场路径物化。
    const CASES: &[Case] = &[
        Case {
            name: "add8_cf_af_pf_zf",
            code: &[0x00, 0xd0, 0x0f, 0x05], // add al, dl; syscall
            rax: 0xff,
            rdx: 0x01,
            initial_flags: 0x202,
            expected_flags: 0x202 | 0x01 | 0x04 | 0x10 | 0x40, // CF|PF|AF|ZF
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "add16_of_sf",
            code: &[0x66, 0x01, 0xd0, 0x0f, 0x05], // add ax, dx; syscall
            rax: 0x7fff,
            rdx: 0x0001,
            initial_flags: 0x202,
            expected_flags: 0x202 | 0x04 | 0x10 | 0x80 | 0x800, // PF|AF|SF|OF
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "sub32_borrow_sf_af",
            code: &[0x29, 0xd0, 0x0f, 0x05], // sub eax, edx; syscall
            rax: 0x10,
            rdx: 0x11,
            initial_flags: 0x202,
            expected_flags: 0x202 | 0x01 | 0x04 | 0x10 | 0x80, // CF|PF|AF|SF (0xffffffff -> low byte 0xff even parity)
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "sub64_of_cf",
            code: &[0x48, 0x29, 0xd0, 0xcc], // sub rax, rdx; int3
            rax: 0x8000_0000_0000_0000,
            rdx: 1,
            initial_flags: 0x202,
            expected_flags: 0x202 | 0x04 | 0x10 | 0x800, // PF|AF|OF (no borrow, low byte 0xff)
            exit: ExecutionExit::Breakpoint,
        },
        Case {
            name: "and32_clears_cf_of",
            code: &[0x21, 0xd0, 0x0f, 0x05], // and eax, edx; syscall
            rax: 0x0f,
            rdx: 0x01,
            initial_flags: 0x202 | 0x01 | 0x800, // CF|OF set initially
            expected_flags: 0x202,               // odd parity (0x01), CF=OF=ZF=SF=0
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "or8_sf_pf",
            code: &[0x08, 0xd0, 0x0f, 0x05], // or al, dl; syscall
            rax: 0x80,
            rdx: 0x01,
            initial_flags: 0x202 | 0x01 | 0x800,
            expected_flags: 0x202 | 0x04 | 0x80, // PF|SF (0x81 has 2 bits -> even parity)
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "xor64_zf_pf",
            code: &[0x48, 0x31, 0xd0, 0xcc], // xor rax, rdx; int3
            rax: 0x1234,
            rdx: 0x1234,
            initial_flags: 0x202 | 0x01 | 0x800,
            expected_flags: 0x202 | 0x04 | 0x40, // PF|ZF
            exit: ExecutionExit::Breakpoint,
        },
        Case {
            name: "inc32_preserves_cf_one",
            code: &[0xff, 0xc0, 0x0f, 0x05], // inc eax; syscall
            rax: 0xffff_ffff,
            rdx: 0,
            initial_flags: 0x202 | 0x01, // CF=1 must survive INC
            expected_flags: 0x202 | 0x01 | 0x04 | 0x10 | 0x40, // CF|PF|AF|ZF
            exit: ExecutionExit::Syscall,
        },
        Case {
            name: "dec8_preserves_cf_zero",
            code: &[0xfe, 0xc8, 0x0f, 0x05], // dec al; syscall
            rax: 0x00,
            rdx: 0,
            initial_flags: 0x202, // CF=0 must survive DEC even on underflow
            expected_flags: 0x202 | 0x04 | 0x10 | 0x80, // PF|AF|SF (0xff)
            exit: ExecutionExit::Syscall,
        },
    ];
    let mut fixture = Fixture::new();
    let entry = Call::prepare(&mut fixture, &Call::registers(0));
    for (index, case) in CASES.iter().enumerate() {
        let pc = CALLEE + (index as u64) * 0x40;
        fixture.publish_x64(pc, case.code);
        let mut registers = ExecutionRegisters {
            pc,
            flags: case.initial_flags,
            ..ExecutionRegisters::default()
        };
        registers.gpr[0] = case.rax;
        registers.gpr[2] = case.rdx;
        Call::write(&fixture, REGISTERS, registers.as_bytes());
        let mut state = Call::caller(&mut fixture);
        let Stop::Fault(fault) = fixture.execute(&entry, &mut state) else {
            panic!("case {} left native code unexpectedly", case.name);
        };
        assert_eq!(
            (fault.signal(), state.pc, state.gpr[0]),
            (libc::SIGTRAP, LAST, case.exit as u64),
            "case {}",
            case.name
        );
        let actual: ExecutionRegisters = Call::read(&fixture, REGISTERS);
        assert_eq!(
            actual.flags, case.expected_flags,
            "case {} flags mismatch: actual={:#x} expected={:#x}",
            case.name, actual.flags, case.expected_flags
        );
    }
    drop(fixture);
    Fixture::complete();
}

/// `interwork_syscall` 8 指令查表分流：命中直通白名单返回 Rust `Boundary(Syscall)`，
/// 置 `EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL` 时原样纯汇编退回 A64 调用方。
#[test]
fn syscall_dispatch_routes_whitelisted_numbers_to_rust_unless_disabled() {
    use asl_abi_shim::{EXECUTION_SYSCALL_SLOTS, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL};
    use core::sync::atomic::AtomicU16;

    let name = format!(
        "{}::syscall_dispatch_routes_whitelisted_numbers_to_rust_unless_disabled",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut registers = Call::registers(39); // x64 SYS_getpid
    registers.gpr[7] = 0x1111;
    let entry = Call::prepare(&mut fixture, &registers);
    fixture.publish_x64(CALLEE, &[0x0f, 0x05]); // SYSCALL

    let map: [AtomicU16; EXECUTION_SYSCALL_SLOTS] = core::array::from_fn(|index| {
        if index == 39 {
            AtomicU16::new(ExecutionConfig::encode_syscall(libc::SYS_getpid as u16))
        } else {
            AtomicU16::new(0)
        }
    });

    // 1. 白名单命中且未禁用：在 x64 下直接退回 Rust Boundary(Syscall) 交 Hosted 直发 Sentry。
    let mut state = Call::caller(&mut fixture);
    state.syscall_map = map.as_ptr() as u64;
    assert_eq!(
        fixture.execute(&entry, &mut state),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(
        (state.isa(), state.pc, state.gpr[0]),
        (Isa::X64, CALLEE + 2, 39)
    );
    assert_eq!(state.gpr[1], CALLEE + 2);
    assert_eq!(state.gpr[11], state.flags);

    // 2. 置 DISABLE_DIRECT_SYSCALL 标志：同一白名单号走纯汇编回 A64 调用方。
    let disabled_view = ExecutionStateView {
        registers: REGISTERS,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL,
        doorbell: 0,
    };
    Call::write(&fixture, VIEW, disabled_view.as_bytes());
    let mut state = Call::caller(&mut fixture);
    state.syscall_map = map.as_ptr() as u64;
    let Stop::Fault(fault) = fixture.execute(&entry, &mut state) else {
        panic!("disabled direct syscall must return to caller's BRK");
    };
    assert_eq!(
        (fault.signal(), state.isa(), state.pc, state.gpr[0]),
        (libc::SIGTRAP, Isa::A64, LAST, ExecutionExit::Syscall as u64)
    );
    drop(fixture);
    Fixture::complete();
}
