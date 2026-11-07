//! 公开直接调用缓存：x64 INT3 命中时按 AAPCS64 调用 A64 函数，映像返回点恢复 x64。
use super::*;
use crate::{
    execution::{EXECUTION_BRIDGE_SLOTS, ExecutionBridge, ExecutionBridgeCache},
    runtime::gate::Gate,
};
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

    /// x64 在 CALLEE 执行 INT3，续点 CALLEE+1 是 SYSCALL；RDI/RSI 是两个加数。
    fn prepare(fixture: &mut Fixture, cached: bool, target: &[u32]) -> (Arc<Executable>, Frame) {
        let mut registers = ExecutionRegisters {
            gpr: std::array::from_fn(|index| 0x100 + index as u64),
            pc: CALLEE,
            ..ExecutionRegisters::default()
        };
        registers.gpr[7] = 11;
        registers.gpr[6] = 31;
        Call::prepare(fixture, &registers);
        let capacity = fixture.space.capacity().unwrap();
        Call::writable(
            fixture,
            Self::CACHE,
            (size_of::<ExecutionBridgeCache>() as u64).next_multiple_of(PAGE),
        );
        Call::writable(fixture, capacity - PAGE, PAGE);
        let entry = Call::publish_entry(fixture, EXECUTION_ENTER, Self::CACHE);
        Call::publish_entry(fixture, EXECUTION_RETURN, Self::CACHE);
        fixture.publish_x64(CALLEE, &[0xcc]);
        fixture.publish_x64(CALLEE + 1, &[0x0f, 0x05]);
        if cached {
            let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
            let bridge = ExecutionBridge {
                pc: CALLEE,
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
        };
        let floating = ExecutionFloatingPoint {
            mxcsr: 0x5f80,
            ..ExecutionFloatingPoint::default()
        };
        Call::write(fixture, Self::CALLBACK, registers.as_bytes());
        let segments = ExecutionSegments { fs: 0x11, gs: 0x22 };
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

    /// 回到 STOP：外层 x64 在续点执行 SYSCALL，RAX 是 A64 结果，被调用方保存的 GPR 不变。
    fn returned(fixture: &Fixture, state: &Frame, caller: &Frame, rax: u64) {
        assert_eq!((state.isa(), state.pc), (Isa::A64, Self::STOP));
        assert_eq!(state.gpr[0], ExecutionExit::Syscall as u64);
        assert_eq!(state.gpr[19..30], caller.gpr[19..30]);
        assert_eq!(state.sp, caller.sp);
        let registers: ExecutionRegisters = Call::read(fixture, REGISTERS);
        assert_eq!(registers.gpr[0], rax);
        assert_eq!(registers.pc, CALLEE + 3);
        for register in crate::state::ExecutionBridgeRecord::CALLEE_SAVED {
            assert_eq!(
                registers.gpr[register],
                0x100 + register as u64,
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
    let mut state = caller.clone();
    Bridge::execute(&mut fixture, &entry, &mut state);
    Bridge::returned(&fixture, &state, &caller, 42);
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
/// 交出前存入记录，返回点再从记录恢复。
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
    let mut state = caller.clone();
    assert_eq!(
        fixture.execute(&entry, &mut state),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(state.isa(), Isa::A64);
    assert_ne!(
        state.execution.state.registers, 0,
        "outer call still in the Frame"
    );
    // SAFETY: 测试执行线程已安装信号处置，窗口随 fixture 存活。
    unsafe { Gate::park(&mut state) }.unwrap();
    assert_eq!(state.execution.state.registers, 0);
    let mut sentry = Frame::new(Isa::A64);
    sentry.gpr = state.gpr;
    sentry.sp = state.sp;
    sentry.flags = state.flags;
    sentry.tls = state.tls;
    sentry.q = state.q;
    sentry.fpcr = state.fpcr;
    sentry.fpsr = state.fpsr;
    sentry.window_size = state.window_size;
    Bridge::execute(&mut fixture, &resume, &mut sentry);
    Bridge::returned(&fixture, &sentry, &caller, 42);
    drop(fixture);
    Fixture::complete();
}
