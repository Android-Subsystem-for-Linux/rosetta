//! 反向回调 `EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN` 纯汇编快路径与冷回退验收。
use super::*;
use asl_abi_shim::{
    EXECUTION_BRIDGE_SLOTS, EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, ExecutionBridge,
    ExecutionBridgeCache,
};
use dynasmrt::{DynasmApi, VecAssembler, aarch64::Aarch64Relocation, dynasm};

struct Callback;

impl Callback {
    const X64_STACK: u64 = STATE + 0x900;
    const BRIDGE_CACHE: u64 = 0x2_0000;
    const BRIDGE_TARGET: u64 = LAST;
    const BRIDGE_STOP: u64 = LAST + 0x100;
    const BRIDGE_RESUME: u64 = CALLEE + 0x20;
    const INNER_PAGE: u64 = 0x4_0000;
    const INNER_VIEW: u64 = Self::INNER_PAGE + 0x400;
    const INNER_STACK: u64 = Self::INNER_PAGE + 0x900;
    const INNER_PC: u64 = CALLEE + 0x400;

    fn publish_callback_entries(fixture: &mut Fixture, bridge_cache: u64) -> Arc<Executable> {
        let call = Call::publish_entry(fixture, EXECUTION_CALL, bridge_cache);
        let ret_pc = IMAGE + EXECUTION_CALLBACK_RETURN as u64;
        let previous = fixture.tables.get(Isa::X64, ret_pc);
        if previous != 0 {
            fixture.arena.withdraw(Isa::X64, ret_pc, previous);
        }
        fixture.publish_source(
            Source::for_execution_entry(
                ret_pc,
                Call::binding(EXECUTION_CALLBACK_RETURN, bridge_cache),
            )
            .unwrap(),
        );
        call
    }

    fn caller(fixture: &mut Fixture, target_pc: u64) -> Frame {
        fixture.publish(LAST, &[0xd420_0000]);
        let mut state = fixture.input(IMAGE + EXECUTION_CALL as u64);
        state.gpr[0] = target_pc;
        state.gpr[1] = VIEW;
        state.gpr[30] = LAST;
        state.window_size = fixture.space.capacity().unwrap();
        state
    }
}

/// 反向回调快进快返：零 Rust 往返，完整透传 16 GPR / 16 XMM / YMM 高半 / 栈参数，
/// 写回 RAX / RDX / R12..R15 / XMM0 / XMM1 / MXCSR，并保持 A64 callee-saved 与 NZCV/FPCR/FPSR。
#[test]
fn callback_call_and_return_preserve_full_register_set_without_leaving_native_code() {
    let name = format!(
        "{}::callback_call_and_return_preserve_full_register_set_without_leaving_native_code",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut registers = ExecutionRegisters {
        flags: 0x202,
        pc: 0xdead_beef,
        ..ExecutionRegisters::default()
    };
    registers.gpr[0] = 0; // RAX
    registers.gpr[4] = Callback::X64_STACK; // RSP
    registers.gpr[6] = 19; // RSI
    registers.gpr[7] = 100; // RDI
    registers.gpr[8] = 7; // R8
    registers.gpr[12] = 30; // R12
    registers.gpr[13] = 0x1313;
    registers.gpr[14] = 0x1414;
    registers.gpr[15] = 0x50; // R15
    registers.vectors[0][..8].copy_from_slice(&10u64.to_le_bytes());
    registers.vectors[0][8..].copy_from_slice(&20u64.to_le_bytes());
    registers.vectors[15][..8].copy_from_slice(&3u64.to_le_bytes());
    registers.vectors[15][8..].copy_from_slice(&4u64.to_le_bytes());
    // YMM2 高 128 位位于 vectors[16 + 2]。
    registers.vectors[18] = [0xab; 16];

    Call::prepare(&mut fixture, &registers);
    let call_entry = Callback::publish_callback_entries(&mut fixture, 0);
    // [X64_STACK + 0] 在压入哨兵后成为 [RSP + 8]（栈参数 0）；[X64_STACK + 8] 成为 [RSP + 16]（新 MXCSR）。
    Call::write(&fixture, Callback::X64_STACK, &23u64.to_le_bytes());
    Call::write(&fixture, Callback::X64_STACK + 8, &0x5f80u32.to_le_bytes());

    let x64_callback: &[u8] = &[
        0x48, 0x89, 0xf8, // mov rax, rdi
        0x48, 0x01, 0xf0, // add rax, rsi
        0x48, 0x03, 0x44, 0x24, 0x08, // add rax, [rsp + 8]
        0x4c, 0x01, 0xe0, // add rax, r12
        0x4c, 0x89, 0xfa, // mov rdx, r15
        0x4c, 0x01, 0xc2, // add rdx, r8
        0xc4, 0xe3, 0x7d, 0x19, 0xd1, 0x01, // vextractf128 xmm1, ymm2, 1
        0x66, 0x41, 0x0f, 0xd4, 0xc7, // paddq xmm0, xmm15
        0x0f, 0xae, 0x54, 0x24, 0x10, // ldmxcsr [rsp + 16]
        0xc3, // ret
    ];
    fixture.publish_x64(CALLEE, x64_callback);

    let input = Callback::caller(&mut fixture, CALLEE);
    let mut actual = input.clone();
    let Stop::Fault(fault) = fixture.execute(&call_entry, &mut actual) else {
        panic!("callback must return to caller's BRK without leaving native code: {actual:?}");
    };
    let expected_rax = 100 + 19 + 23 + 30;
    let expected_rdx = 0x50 + 7;
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!((actual.isa(), actual.pc), (Isa::A64, LAST));
    assert_eq!(actual.gpr[0], ExecutionExit::Returned as u64);
    assert_eq!(actual.gpr[1], expected_rax);
    assert_eq!(actual.sp, input.sp);
    assert_eq!(actual.gpr[18], input.gpr[18]);
    assert_eq!(actual.gpr[19..30], input.gpr[19..30]);
    assert_eq!(
        (actual.flags, actual.fpcr, actual.fpsr),
        (input.flags, input.fpcr, input.fpsr)
    );
    assert_eq!(actual.execution.state.registers, 0);
    for (got, want) in actual.q[8..16].iter().zip(&input.q[8..16]) {
        assert_eq!(&got[..8], &want[..8]);
    }

    let returned: ExecutionRegisters = Call::read(&fixture, REGISTERS);
    assert_eq!(returned.gpr[0], expected_rax);
    assert_eq!(returned.gpr[2], expected_rdx);
    assert_eq!(
        returned.gpr[12..16],
        [30, 0x1313, 0x1414, 0x50],
        "callee-saved R12..R15 written back"
    );
    assert_eq!(&returned.vectors[0][..8], &13u64.to_le_bytes());
    assert_eq!(&returned.vectors[0][8..], &24u64.to_le_bytes());
    assert_eq!(returned.vectors[1], [0xab; 16]);
    let floating: ExecutionFloatingPoint = Call::read(&fixture, FLOATING);
    assert_eq!(floating.mxcsr, 0x5f80);
    drop(fixture);
    Fixture::complete();
}

/// 压入哨兵返回地址触发缺页时，无副作用退回 `Boundary(ExecutionCall)`，恢复写权限后重试成功。
#[test]
fn callback_call_retries_stack_write_fault_without_side_effects() {
    let name = format!(
        "{}::callback_call_retries_stack_write_fault_without_side_effects",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let host_page = fixture.space.host_page_size();
    let fault_page = 0x1_8000;
    let mut registers = ExecutionRegisters {
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    registers.gpr[4] = fault_page + 0x100;
    registers.gpr[7] = 41;
    Call::prepare(&mut fixture, &registers);
    let call_entry = Callback::publish_callback_entries(&mut fixture, 0);
    // lea rax, [rdi + 1]; ret
    fixture.publish_x64(CALLEE, &[0x48, 0x8d, 0x47, 0x01, 0xc3]);

    // SAFETY: 夹具独占窗口，当前无运行中的执行者。
    unsafe { fixture.space.unmap(fault_page, host_page) }.unwrap();
    let input = Callback::caller(&mut fixture, CALLEE);
    let mut state = input.clone();
    assert_eq!(
        fixture.execute(&call_entry, &mut state),
        Stop::Boundary(ExitKind::ExecutionCall)
    );
    assert_eq!(
        (state.isa(), state.pc, state.gpr[0], state.gpr[1]),
        (Isa::A64, IMAGE + EXECUTION_CALL as u64, CALLEE, VIEW)
    );
    assert_eq!(state.flags, input.flags);
    assert_eq!(state.execution.state.registers, 0);
    for (got, want) in state.q[8..16].iter().zip(&input.q[8..16]) {
        assert_eq!(&got[..8], &want[..8]);
    }

    Call::writable(&mut fixture, fault_page, host_page);
    let Stop::Fault(fault) = fixture.execute(&call_entry, &mut state) else {
        panic!("retried callback must reach caller's BRK");
    };
    assert_eq!(
        (fault.signal(), state.pc, state.gpr[0], state.gpr[1]),
        (libc::SIGTRAP, LAST, ExecutionExit::Returned as u64, 42)
    );
    drop(fixture);
    Fixture::complete();
}

/// x87 栈非空（入场或返回时 `FTW != 0xffff`）安全退回 Rust 冷路径处理。
#[test]
fn callback_with_non_empty_x87_stack_falls_back_to_slow_path() {
    let name = format!(
        "{}::callback_with_non_empty_x87_stack_falls_back_to_slow_path",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut registers = ExecutionRegisters {
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    registers.gpr[4] = Callback::X64_STACK;
    Call::prepare(&mut fixture, &registers);
    let call_entry = Callback::publish_callback_entries(&mut fixture, 0);
    // fld1; ret
    fixture.publish_x64(CALLEE, &[0xd9, 0xe8, 0xc3]);

    // 1. 入场时 FTW != 0xffff -> 退回 Boundary(ExecutionCall)。
    let dirty = ExecutionFloatingPoint {
        status: 0x3fff_0000_037f,
        ..ExecutionFloatingPoint::default()
    };
    Call::write(&fixture, FLOATING, dirty.as_bytes());
    let mut state = Callback::caller(&mut fixture, CALLEE);
    assert_eq!(
        fixture.execute(&call_entry, &mut state),
        Stop::Boundary(ExitKind::ExecutionCall)
    );
    assert_eq!(state.isa(), Isa::A64);

    // 2. 入场时 FTW == 0xffff，回调执行 FLD1 使返回时 FTW != 0xffff -> 退回 ExecutionCallbackReturn。
    Call::write(
        &fixture,
        FLOATING,
        ExecutionFloatingPoint::default().as_bytes(),
    );
    let mut state = Callback::caller(&mut fixture, CALLEE);
    assert_eq!(
        fixture.execute(&call_entry, &mut state),
        Stop::Boundary(ExitKind::ExecutionCallbackReturn)
    );
    assert_eq!(
        (state.isa(), state.pc),
        (Isa::X64, IMAGE + EXECUTION_CALLBACK_RETURN as u64)
    );
    assert_ne!((state.x87_status >> 32) as u16, 0xffff);
    drop(fixture);
    Fixture::complete();
}

/// 双向嵌套：外层 x64 经 `shim_bridge` 调 A64 -> A64 经 `EXECUTION_CALL` 调内层 x64 回调 ->
/// 内层回调经 `EXECUTION_CALLBACK_RETURN` 快返 -> A64 经 `EXECUTION_RETURN` 返外层 x64，全程零 Rust 往返。
#[test]
fn callback_nested_inside_bridge_parks_and_restores_outer_bridge() {
    let name = format!(
        "{}::callback_nested_inside_bridge_parks_and_restores_outer_bridge",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
    let mut outer_regs = ExecutionRegisters {
        pc: CALLEE,
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    outer_regs.gpr[4] = STATE + 0x800; // RSP -> BRIDGE_RESUME
    outer_regs.gpr[7] = 10; // RDI
    outer_regs.gpr[6] = 5; // RSI
    Call::prepare(&mut fixture, &outer_regs);
    let capacity = fixture.space.capacity().unwrap();
    Call::writable(
        &mut fixture,
        Callback::BRIDGE_CACHE,
        (size_of::<ExecutionBridgeCache>() as u64).next_multiple_of(PAGE),
    );
    let host_page = fixture.space.host_page_size();
    Call::writable(&mut fixture, capacity - host_page, host_page);
    Call::writable(&mut fixture, Callback::INNER_PAGE, host_page);

    let enter_entry = Call::publish_entry(&mut fixture, EXECUTION_ENTER, Callback::BRIDGE_CACHE);
    Call::publish_entry(&mut fixture, EXECUTION_RETURN, Callback::BRIDGE_CACHE);
    Callback::publish_callback_entries(&mut fixture, Callback::BRIDGE_CACHE);

    // 外层 x64：INT3（bridge -> BRIDGE_TARGET）；续点 RET -> BRIDGE_RESUME（SYSCALL）。
    Call::write(
        &fixture,
        STATE + 0x800,
        &Callback::BRIDGE_RESUME.to_le_bytes(),
    );
    fixture.publish_x64(CALLEE, &[0xcc]);
    fixture.publish_x64(CALLEE + 1, &[0xc3]);
    fixture.publish_x64(Callback::BRIDGE_RESUME, &[0x0f, 0x05]);
    let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let bridge = ExecutionBridge {
        pc: CALLEE,
        seq: 0,
        target: Callback::BRIDGE_TARGET,
        continuation: CALLEE + 1,
    };
    Call::write(
        &fixture,
        Callback::BRIDGE_CACHE + slot * size_of::<ExecutionBridge>() as u64,
        bridge.as_bytes(),
    );

    // 内层回调：lea rax, [rdi + 7]; ret（RDI=20 -> RAX=27）。
    let mut inner_regs = ExecutionRegisters {
        flags: 0x202,
        ..ExecutionRegisters::default()
    };
    inner_regs.gpr[4] = Callback::INNER_STACK;
    inner_regs.gpr[7] = 20;
    let inner_view = ExecutionStateView {
        registers: Callback::INNER_PAGE,
        segments: Callback::INNER_PAGE + 0x300,
        floating_point: Callback::INNER_PAGE + 0x340,
        flags: 0,
        doorbell: 0,
    };
    Call::write(&fixture, Callback::INNER_PAGE, inner_regs.as_bytes());
    Call::write(
        &fixture,
        inner_view.segments,
        ExecutionSegments::default().as_bytes(),
    );
    Call::write(
        &fixture,
        inner_view.floating_point,
        ExecutionFloatingPoint::default().as_bytes(),
    );
    Call::write(&fixture, Callback::INNER_VIEW, inner_view.as_bytes());
    fixture.publish_x64(Callback::INNER_PC, &[0x48, 0x8d, 0x47, 0x07, 0xc3]);

    // A64 BRIDGE_TARGET(x0=10, x1=5): 调 EXECUTION_CALL(INNER_PC, INNER_VIEW)，返回 x1(27) + 10 + 5 = 42。
    let mut target = VecAssembler::<Aarch64Relocation>::new(0);
    dynasm!(target; .arch aarch64
        ; stp x29, x30, [sp, #-32]!
        ; stp x19, x20, [sp, #16]
        ; add x19, x0, x1
        ; mov x0, #Callback::INNER_PC
        ; movz x1, #4, lsl #16
        ; add x1, x1, #0x400
    );
    target.push_u32(Fixture::branch(
        Callback::BRIDGE_TARGET + target.offset().0 as u64,
        IMAGE + EXECUTION_CALL as u64,
        true,
    ));
    let cont = target.offset().0;
    dynasm!(target; .arch aarch64
        ; add x0, x19, x1
        ; ldp x19, x20, [sp, #16]
        ; ldp x29, x30, [sp], #32
        ; ret
    );
    let bytes = target.finalize().unwrap();
    fixture.publish_source(
        Source::new(
            Isa::A64,
            Callback::BRIDGE_TARGET + cont as u64,
            &bytes[cont..],
        )
        .unwrap(),
    );
    fixture.publish_source(Source::new(Isa::A64, Callback::BRIDGE_TARGET, &bytes[..cont]).unwrap());

    fixture.publish(Callback::BRIDGE_STOP, &[0xd420_0000]);
    let mut state = fixture.input(IMAGE);
    state.gpr[0] = VIEW;
    state.gpr[30] = Callback::BRIDGE_STOP;
    state.sp = capacity - 0x100;
    state.window_size = capacity;

    let Stop::Fault(fault) = fixture.execute(&enter_entry, &mut state) else {
        panic!("nested bridge+callback must stay in native code: {state:?}");
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!(
        (state.isa(), state.pc, state.gpr[0]),
        (
            Isa::A64,
            Callback::BRIDGE_STOP,
            ExecutionExit::Syscall as u64
        )
    );
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, REGISTERS).gpr[0],
        42
    );
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, Callback::INNER_PAGE).gpr[0],
        27
    );
    drop(fixture);
    Fixture::complete();
}
