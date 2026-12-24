//! 公开直接调用缓存：x64 INT3 命中时按 AAPCS64 调用 A64 函数，映像返回点恢复 x64，
//! 并直接完成续点（bridge 的 RET）回到 RESUME。
use super::*;
use crate::runtime::gate::{AccessFault, Gate};
use asl_abi_shim::{EXECUTION_BRIDGE_SLOTS, ExecutionBridge, ExecutionBridgeCache};
use dynasmrt::{DynasmApi, VecAssembler, aarch64::Aarch64Relocation, dynasm};

struct Bridge;

impl Bridge {
    const CACHE: u64 = 0x10000;
    const TARGET: u64 = LAST;
    const STOP: u64 = LAST + 0x100;
    /// 嵌套回调的状态页与 x64 代码。
    const CALLBACK: u64 = 0xb000;
    const CALLBACK_VIEW: u64 = Self::CALLBACK + 0x400;
    const CALLBACK_PC: u64 = CALLEE + 0x400;
    const ADD_X0_X0_X1: u32 = 0x8b01_0000;
    /// x64 栈顶，保存 bridge 的 RET 要回到的 RESUME。
    const STACK: u64 = STATE + 0x800;
    const RESUME: u64 = CALLEE + 0x20;

    /// x64 在 CALLEE 执行 INT3，续点 CALLEE+1 是 RET，回到的 RESUME 是 SYSCALL；
    /// RDI/RSI 是两个加数。
    fn prepare(fixture: &mut Fixture, cached: bool, target: &[u32]) -> (Arc<Executable>, Frame) {
        Self::prepare_with(fixture, cached, target, &[0x0f, 0x05])
    }

    /// 同 [`Self::prepare`]，RESUME 是 `resume`（须以 SYSCALL 结束）。
    fn prepare_with(
        fixture: &mut Fixture,
        cached: bool,
        target: &[u32],
        resume: &[u8],
    ) -> (Arc<Executable>, Frame) {
        Call::prepare(fixture, &Self::registers());
        let capacity = fixture.space.capacity().unwrap();
        Call::writable(
            fixture,
            Self::CACHE,
            (size_of::<ExecutionBridgeCache>() as u64).next_multiple_of(PAGE),
        );
        Call::writable(fixture, capacity - PAGE, PAGE);
        let entry = Call::publish_entry(fixture, EXECUTION_ENTER, Self::CACHE);
        Call::publish_entry(fixture, EXECUTION_RETURN, Self::CACHE);
        Call::write(fixture, Self::STACK, &Self::RESUME.to_le_bytes());
        fixture.publish_x64(CALLEE, &[0xcc]);
        fixture.publish_x64(CALLEE + 1, &[0xc3]);
        fixture.publish_x64(Self::RESUME, resume);
        if cached {
            let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
            let bridge = ExecutionBridge {
                pc: CALLEE,
                seq: 0,
                target: Self::TARGET,
                continuation: CALLEE + 1,
            };
            Call::write(
                fixture,
                Self::CACHE + slot * size_of::<ExecutionBridge>() as u64,
                bridge.as_bytes(),
            );
        }
        if !target.is_empty() {
            fixture.publish(Self::TARGET, target);
        }
        fixture.publish(Self::STOP, &[0xd420_0000]);
        let mut state = fixture.input(IMAGE);
        state.gpr[0] = VIEW;
        state.gpr[30] = Self::STOP;
        state.sp = capacity - 0x100;
        state.window_size = capacity;
        (entry, state)
    }

    /// enter 时的公开寄存器：RDI/RSI 是两个加数，RSP 指向 RESUME，其余 GPR 可辨认。
    fn registers() -> ExecutionRegisters {
        let mut registers = ExecutionRegisters {
            gpr: std::array::from_fn(|index| 0x100 + index as u64),
            pc: CALLEE,
            ..ExecutionRegisters::default()
        };
        registers.gpr[7] = 11;
        registers.gpr[6] = 31;
        registers.gpr[4] = Self::STACK;
        registers
    }

    /// enter 时的 GPR 在 bridge 的 RET 之后的值：只有 RSP 弹出了返回地址。
    fn preserved(register: usize) -> u64 {
        Self::registers().gpr[register] + if register == 4 { 8 } else { 0 }
    }

    /// 从同一组公开寄存器再调用一次 bridge，返回 x64 结束时的寄存器。
    fn rerun(fixture: &mut Fixture, entry: &Arc<Executable>, caller: &Frame) -> ExecutionRegisters {
        Call::write(fixture, REGISTERS, Self::registers().as_bytes());
        let mut state = caller.clone();
        Self::execute(fixture, entry, &mut state);
        assert_eq!(
            (state.pc, state.gpr[0]),
            (Self::STOP, ExecutionExit::Syscall as u64)
        );
        Call::read(fixture, REGISTERS)
    }

    /// A64 目标再次调用 enter 运行 x64 回调（ADD RAX,1；SYSCALL），返回回调的 RAX+24。
    fn callback(fixture: &mut Fixture) {
        Call::writable(fixture, Self::CALLBACK, PAGE);
        let mut registers = ExecutionRegisters {
            pc: Self::CALLBACK_PC,
            ..ExecutionRegisters::default()
        };
        registers.gpr[0] = 17;
        let view = ExecutionStateView {
            registers: Self::CALLBACK,
            segments: Self::CALLBACK + 0x300,
            floating_point: Self::CALLBACK + 0x340,
            flags: 0,
            doorbell: 0,
        };
        let floating = ExecutionFloatingPoint {
            mxcsr: 0x5f80,
            ..ExecutionFloatingPoint::default()
        };
        Call::write(fixture, Self::CALLBACK, registers.as_bytes());
        let segments = ExecutionSegments {
            fs: 0x11,
            gs: 0x22,
            ..ExecutionSegments::default()
        };
        Call::write(fixture, view.segments, segments.as_bytes());
        Call::write(fixture, view.floating_point, floating.as_bytes());
        Call::write(fixture, Self::CALLBACK_VIEW, view.as_bytes());
        fixture.publish_x64(Self::CALLBACK_PC, &X64_CODE);
        let mut target = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(target; .arch aarch64
            ; stp x29, x30, [sp, #-16]!
            ; mov x0, #Self::CALLBACK_VIEW
        );
        target.push_u32(Fixture::branch(
            Self::TARGET + target.offset().0 as u64,
            IMAGE,
            true,
        ));
        let continuation = target.offset().0;
        dynasm!(target; .arch aarch64
            ; mov x9, #Self::CALLBACK
            ; ldr x0, [x9]
            ; add x0, x0, #24
            ; ldp x29, x30, [sp], #16
            ; ret
        );
        let bytes = target.finalize().unwrap();
        fixture.publish_source(
            Source::new(
                Isa::A64,
                Self::TARGET + continuation as u64,
                &bytes[continuation..],
            )
            .unwrap(),
        );
        fixture
            .publish_source(Source::new(Isa::A64, Self::TARGET, &bytes[..continuation]).unwrap());
    }

    /// 回到 STOP：外层 x64 在 RESUME 执行 SYSCALL，RAX 是 A64 结果，被调用方保存的 GPR
    /// 不变（RSP 已弹出返回地址）。
    fn returned(fixture: &Fixture, state: &Frame, caller: &Frame, rax: u64) {
        assert_eq!((state.isa(), state.pc), (Isa::A64, Self::STOP));
        assert_eq!(state.gpr[0], ExecutionExit::Syscall as u64);
        assert_eq!(state.gpr[19..30], caller.gpr[19..30]);
        assert_eq!(state.sp, caller.sp);
        let registers: ExecutionRegisters = Call::read(fixture, REGISTERS);
        assert_eq!(registers.gpr[0], rax);
        assert_eq!(registers.pc, Self::RESUME + 2);
        for register in crate::state::ExecutionBridgeRecord::CALLEE_SAVED {
            assert_eq!(
                registers.gpr[register],
                Self::preserved(register),
                "GPR {register}"
            );
        }
        assert_eq!(
            Call::read::<ExecutionFloatingPoint>(fixture, FLOATING),
            ExecutionFloatingPoint::default()
        );
    }

    fn execute(fixture: &mut Fixture, entry: &Arc<Executable>, state: &mut Frame) {
        let stop = fixture.execute(entry, state);
        let Stop::Fault(fault) = stop else {
            panic!(
                "bridge did not return to the caller: stop={stop:?} isa={:?} pc={:#x}",
                state.isa(),
                state.pc
            );
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
    }

    fn sentry_frame(state: &Frame) -> Frame {
        let mut sentry = Frame::new(Isa::A64);
        sentry.gpr = state.gpr;
        sentry.sp = state.sp;
        sentry.flags = state.flags;
        sentry.tls = state.tls;
        sentry.q = state.q;
        sentry.fpcr = state.fpcr;
        sentry.fpsr = state.fpsr;
        sentry.window_size = state.window_size;
        sentry
    }

    fn relocate_state(fixture: &mut Fixture) -> ExecutionStateView {
        let view = ExecutionStateView {
            registers: 0xa000 - 64,
            segments: 0xc000 - 8,
            floating_point: 0xe000 - 8,
            flags: 0,
            doorbell: 0,
        };
        Call::writable(fixture, 0x9000, 6 * PAGE);
        for (from, to, size) in [
            (REGISTERS, view.registers, size_of::<ExecutionRegisters>()),
            (SEGMENTS, view.segments, size_of::<ExecutionSegments>()),
            (
                FLOATING,
                view.floating_point,
                size_of::<ExecutionFloatingPoint>(),
            ),
        ] {
            let mut bytes = vec![0; size];
            assert_eq!(
                rustix::io::pread(&fixture.file, &mut bytes, from).unwrap(),
                size
            );
            Call::write(fixture, to, &bytes);
        }
        Call::write(fixture, VIEW, view.as_bytes());
        view
    }

    fn missing_state_page(address: u64, protection: i32) {
        let mut fixture = Fixture::with_capacity(2 * CAPACITY);
        let (entry, caller) = Self::prepare(&mut fixture, true, &[Self::ADD_X0_X0_X1, SVC, RET]);
        let resume = fixture.publish(Self::TARGET + 8, &[RET]);
        let return_entry = Call::publish_entry(&mut fixture, EXECUTION_RETURN, Self::CACHE);
        let view = Self::relocate_state(&mut fixture);
        let mut state = caller.clone();
        assert_eq!(
            fixture.execute(&entry, &mut state),
            Stop::Boundary(ExitKind::Syscall)
        );
        // SAFETY: 夹具独占仍存活的窗口，当前线程的信号处置已安装。
        unsafe { Gate::park(&mut state) }.unwrap();
        let mut sentry = Self::sentry_frame(&state);
        // SAFETY: 上次原生执行已结束，映射变更只影响本夹具的公开状态页。
        unsafe { fixture.space.protect(address, PAGE, protection) }.unwrap();
        assert_eq!(
            fixture.execute(&resume, &mut sentry),
            Stop::Boundary(ExitKind::ExecutionReturn)
        );
        assert_eq!(
            (sentry.isa(), sentry.pc),
            (Isa::A64, IMAGE + EXECUTION_RETURN as u64)
        );
        assert_eq!(sentry.gpr, state.gpr);
        assert_eq!(sentry.sp, state.sp);
        // SAFETY: 同上，故障应在提交 ISA 切换之前返回。
        let error = unsafe { Gate::bridge_return(&mut sentry) }.unwrap_err();
        let fault = error
            .get_ref()
            .unwrap()
            .downcast_ref::<AccessFault>()
            .unwrap();
        assert_eq!((fault.address, fault.write), (address, true));
        assert_eq!(sentry.isa(), Isa::A64);
        assert_eq!(sentry.gpr, state.gpr);
        Call::writable(&mut fixture, address, PAGE);
        Self::execute(&mut fixture, &return_entry, &mut sentry);
        assert_eq!(
            (sentry.pc, sentry.gpr[0]),
            (Self::STOP, ExecutionExit::Syscall as u64)
        );
        let registers: ExecutionRegisters = Call::read(&fixture, view.registers);
        assert_eq!((registers.gpr[0], registers.pc), (42, Bridge::RESUME + 2));
        assert_eq!(sentry.gpr[19..30], caller.gpr[19..30]);
    }
}

#[test]
fn cached_bridge_calls_a64_without_leaving_native_code() {
    let name = format!(
        "{}::cached_bridge_calls_a64_without_leaving_native_code",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[Bridge::ADD_X0_X0_X1, RET]);
    // 续点的 RET 在 bridge 内完成：撤下它的产物后仍直接回到 RESUME。
    let continuation = fixture.tables.get(Isa::X64, CALLEE + 1);
    fixture.arena.withdraw(Isa::X64, CALLEE + 1, continuation);
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    Bridge::returned(&fixture, &state, &caller, 42);
    drop(fixture);
    Fixture::complete();
}

/// 返回地址不低于 2^47 时停在续点：RET 自己报告 #GP，RSP 不弹出。
#[test]
fn a_high_return_address_is_left_to_the_continuation() {
    let name = format!(
        "{}::a_high_return_address_is_left_to_the_continuation",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[Bridge::ADD_X0_X0_X1, RET]);
    Call::write(&fixture, Bridge::STACK, &(1u64 << 60).to_le_bytes());
    let mut state = caller.clone();
    let Stop::Fault(fault) = fixture.execute(&entry, &mut state) else {
        panic!("RET to a non-canonical address must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!((state.isa(), state.pc), (Isa::X64, CALLEE + 1));
    assert_eq!((state.gpr[0], state.gpr[4]), (42, Bridge::STACK));
    drop(fixture);
    Fixture::complete();
}

/// 目标在调用方的 FPCR 下运行，返回后恢复 x64 的 FPCR；FPSR 两侧共用（同 Box64 call_n）。
#[test]
fn cached_bridge_switches_fpcr_for_the_target_and_shares_fpsr() {
    let name = format!(
        "{}::cached_bridge_switches_fpcr_for_the_target_and_shares_fpsr",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    // MRS X0,FPCR；MRS X1,FPSR；RET。RESUME：ADDSD XMM0,XMM1；SYSCALL。
    let (entry, caller) = Bridge::prepare_with(
        &mut fixture,
        true,
        &[0xd53b_4400, 0xd53b_4421, RET],
        &[0xf2, 0x0f, 0x58, 0xc1, 0x0f, 0x05],
    );
    let mut registers: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    registers.vectors[0][..8].copy_from_slice(&1.0f64.to_bits().to_le_bytes());
    registers.vectors[1][..8].copy_from_slice(&2f64.powi(-60).to_bits().to_le_bytes());
    Call::write(&fixture, REGISTERS, registers.as_bytes());
    // 调用方向正无穷舍入且有累计位；公开 MXCSR 为就近舍入。
    assert_eq!((caller.fpcr, caller.fpsr), (0x0040_0000, 0x0800_0001));
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    assert_eq!(
        (state.pc, state.gpr[0]),
        (Bridge::STOP, ExecutionExit::Syscall as u64)
    );
    let registers: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    assert_eq!(registers.pc, Bridge::RESUME + 6);
    // 目标看到调用方的 FPCR，以及 x64 入场时清零的 FPSR。
    assert_eq!((registers.gpr[0], registers.gpr[2]), (0x0040_0000, 0));
    // 返回后按 MXCSR 就近舍入：1 + 2^-60 仍是 1。
    assert_eq!(&registers.vectors[0][..8], &1.0f64.to_bits().to_le_bytes());
    // enter 返回调用方时两者都恢复为调用方的值。
    assert_eq!((state.fpcr, state.fpsr), (caller.fpcr, caller.fpsr));
    drop(fixture);
    Fixture::complete();
}

/// 两段的入口经查找缓存：返回地址处的代码或目标被替换、目标被撤下后都按新入口执行。
#[test]
fn bridge_follows_replaced_and_withdrawn_entries() {
    let name = format!(
        "{}::bridge_follows_replaced_and_withdrawn_entries",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[Bridge::ADD_X0_X0_X1, RET]);
    for _ in 0..2 {
        let registers = Bridge::rerun(&mut fixture, &entry, &caller);
        assert_eq!((registers.gpr[0], registers.pc), (42, Bridge::RESUME + 2));
    }
    // ADD RAX,100；SYSCALL。
    fixture.publish_x64(Bridge::RESUME, &[0x48, 0x83, 0xc0, 0x64, 0x0f, 0x05]);
    let registers = Bridge::rerun(&mut fixture, &entry, &caller);
    assert_eq!((registers.gpr[0], registers.pc), (142, Bridge::RESUME + 6));
    // SUB X0,X0,X1：11 - 31 + 100。
    let replaced = fixture.publish(Bridge::TARGET, &[0xcb01_0000, RET]);
    let registers = Bridge::rerun(&mut fixture, &entry, &caller);
    assert_eq!(registers.gpr[0], 80);
    fixture
        .arena
        .withdraw(Isa::A64, Bridge::TARGET, replaced.native_entry());
    fixture.publish(Bridge::TARGET, &[Bridge::ADD_X0_X0_X1, RET]);
    let registers = Bridge::rerun(&mut fixture, &entry, &caller);
    assert_eq!(registers.gpr[0], 142);
    drop(fixture);
    Fixture::complete();
}

/// 编译期折叠了缓存条目的 INT3 从调用段的 BRIDGE_DIRECT 进入：缓存为空时也直接调用。
#[test]
fn folded_bridge_skips_the_cache_probe() {
    let name = format!(
        "{}::folded_bridge_skips_the_cache_probe",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, false, &[Bridge::ADD_X0_X0_X1, RET]);
    let probing = fixture.tables.get(Isa::X64, CALLEE);
    fixture.arena.withdraw(Isa::X64, CALLEE, probing);
    let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let reads = crate::source::Reads::new(
        vec![(
            Bridge::CACHE + slot * size_of::<ExecutionBridge>() as u64,
            Arc::from([0u8; size_of::<ExecutionBridge>()].as_slice()),
        )],
        Some(crate::source::Bridge {
            pc: CALLEE,
            target: Bridge::TARGET,
            continuation: CALLEE + 1,
        }),
    )
    .unwrap();
    fixture.publish_source(
        Source::new(Isa::X64, CALLEE, &[0xcc][..])
            .unwrap()
            .with_reads(reads),
    );
    for _ in 0..2 {
        let mut state = caller.clone();
        Call::write(&fixture, REGISTERS, Bridge::registers().as_bytes());
        Call::write(&fixture, Bridge::STACK, &Bridge::RESUME.to_le_bytes());
        Bridge::execute(&mut fixture, &entry, &mut state);
        Bridge::returned(&fixture, &state, &caller, 42);
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn uncached_int3_returns_a_breakpoint_event() {
    let name = format!(
        "{}::uncached_int3_returns_a_breakpoint_event",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, false, &[]);
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    assert_eq!(
        (state.pc, state.gpr[0]),
        (Bridge::STOP, ExecutionExit::Breakpoint as u64)
    );
    let registers: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    assert_eq!((registers.pc, registers.gpr[7]), (CALLEE + 1, 11));
    drop(fixture);
    Fixture::complete();
}

#[test]
fn only_a_bare_int3_at_the_registered_address_calls_directly() {
    let name = format!(
        "{}::only_a_bare_int3_at_the_registered_address_calls_directly",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[Bridge::ADD_X0_X0_X1, RET]);
    // DS 前缀的 INT3 从 CALLEE-1 开始，INT3 字节仍在登记的 CALLEE。
    fixture.publish_x64(CALLEE - 1, &[0x3e, 0xcc]);
    let mut registers = Bridge::registers();
    registers.pc = CALLEE - 1;
    Call::write(&fixture, REGISTERS, registers.as_bytes());
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    assert_eq!(
        (state.pc, state.gpr[0]),
        (Bridge::STOP, ExecutionExit::Breakpoint as u64)
    );
    let registers: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    assert_eq!(
        (registers.pc, registers.gpr[0]),
        (CALLEE + 1, Bridge::registers().gpr[0])
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn nested_callback_parks_and_restores_the_outer_call() {
    let name = format!(
        "{}::nested_callback_parks_and_restores_the_outer_call",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[]);
    Bridge::callback(&mut fixture);
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    // 回调的 RAX 17+1，A64 目标返回 18+24。
    Bridge::returned(&fixture, &state, &caller, 42);
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, Bridge::CALLBACK).gpr[0],
        18
    );
    drop(fixture);
    Fixture::complete();
}

/// A64 目标在调用中途经 Sentry 往返：Context 只带回 A64 架构现场，外层调用须在
/// 交出前存入记录，返回点再从记录恢复；x64 已写回的延迟标志不能污染 A64 PSTATE。
#[test]
fn outer_call_parked_before_a_sentry_round_trip_returns_from_the_record() {
    let name = format!(
        "{}::outer_call_parked_before_a_sentry_round_trip_returns_from_the_record",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(2 * CAPACITY);
    let (entry, caller) = Bridge::prepare(&mut fixture, true, &[Bridge::ADD_X0_X0_X1, SVC, RET]);
    let resume = fixture.publish(Bridge::TARGET + 8, &[RET]);
    // XOR EAX,EAX；ADD BYTE [RSP-8],1（把前一条延迟记录发布到 Frame.deferred）；INT3。
    fixture.publish_x64(
        CALLEE - 7,
        &[0x31, 0xc0, 0x80, 0x44, 0x24, 0xf8, 0x01, 0xcc],
    );
    let mut registers = Bridge::registers();
    registers.pc = CALLEE - 7;
    registers.flags = 0x246;
    Call::write(&fixture, REGISTERS, registers.as_bytes());
    let mut state = caller.clone();
    assert_eq!(
        fixture.execute(&entry, &mut state),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(state.isa(), Isa::A64);
    assert_eq!(state.deferred, [0; 4]);
    assert_eq!(
        state.flags & !Frame::NZCV_MASK,
        caller.flags & !Frame::NZCV_MASK
    );
    assert_ne!(
        state.execution.state.registers, 0,
        "outer call still in the Frame"
    );
    // SAFETY: 测试执行线程已安装信号处置，窗口随 fixture 存活。
    unsafe { Gate::park(&mut state) }.unwrap();
    assert_eq!(state.execution.state.registers, 0);
    let mut sentry = Bridge::sentry_frame(&state);
    Bridge::execute(&mut fixture, &resume, &mut sentry);
    Bridge::returned(&fixture, &sentry, &caller, 42);
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, REGISTERS).flags,
        0x202
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn parked_bridge_retries_missing_or_read_only_state_pages_before_switching_isa() {
    let name = format!(
        "{}::parked_bridge_retries_missing_or_read_only_state_pages_before_switching_isa",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    for (region, address) in [
        ("registers", 0xa000),
        ("segments", 0xc000),
        ("floating point", 0xe000),
    ] {
        for protection in [libc::PROT_NONE, libc::PROT_READ] {
            eprintln!("bridge state region={region} page={address:#x} protection={protection}");
            Bridge::missing_state_page(address, protection);
        }
    }
    Fixture::complete();
}
