//! 公开直接调用缓存：x64 INT3 命中时按 AAPCS64 调用 A64 函数，映像返回点恢复 x64，
//! 并直接完成续点（bridge 的 RET）回到 RESUME。
mod fixture;

use super::*;
use crate::runtime::gate::Gate;
use asl_abi_shim::{EXECUTION_BRIDGE_SLOTS, ExecutionBridge};
use fixture::Bridge;

#[test]
fn cached_bridge_calls_a64_without_leaving_native_code() {
    let name = format!(
        "{}::cached_bridge_calls_a64_without_leaving_native_code",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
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
        ("registers", 0x4_4000),
        ("segments", 0x4_c000),
        ("floating point", 0x5_4000),
    ] {
        for protection in [libc::PROT_NONE, libc::PROT_READ] {
            eprintln!("bridge state region={region} page={address:#x} protection={protection}");
            Bridge::missing_state_page(address, protection);
        }
    }
    Fixture::complete();
}
