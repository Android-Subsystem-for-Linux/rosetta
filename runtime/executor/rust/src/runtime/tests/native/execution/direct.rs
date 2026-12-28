//! D3a/D3b 原生互调验收：`EXECUTION_RETURN` 直跳 `shim_interwork_bridge_return`、
//! 16 项 L1D 返回缓存失效、`_slow` 恢复 `Frame.pc`、粘滞 YMM/x87+MMX 跳过与无 `MRS FPCR` 离场。
use super::*;
use crate::runtime::gate::Gate;
use asl_abi_shim::{
    EXECUTION_BRIDGE_SLOTS, EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, EXECUTION_VIEW_ZERO_X87,
    EXECUTION_VIEW_ZERO_YMM, ExecutionBridge, ExecutionBridgeCache,
};
use std::sync::atomic::{AtomicU32, Ordering};

const CACHE: u64 = 0x2_0000;
const TARGET: u64 = LAST;
const STOP: u64 = LAST + 0x100;
const STACK: u64 = STATE + 0x800;
const RESUME: u64 = CALLEE + 0x20;
const ADD_X0_X0_X1: u32 = 0x8b01_0000;

fn bridge_registers() -> ExecutionRegisters {
    let mut registers = ExecutionRegisters {
        gpr: std::array::from_fn(|index| 0x100 + index as u64),
        pc: CALLEE,
        ..ExecutionRegisters::default()
    };
    registers.gpr[7] = 11;
    registers.gpr[6] = 31;
    registers.gpr[4] = STACK;
    registers
}

fn setup_direct_bridge(fixture: &mut Fixture, target_words: &[u32]) -> (Arc<Executable>, Frame) {
    Call::prepare(fixture, &bridge_registers());
    let capacity = fixture.space.capacity().unwrap();
    Call::writable(
        fixture,
        CACHE,
        (size_of::<ExecutionBridgeCache>() as u64).next_multiple_of(PAGE),
    );
    let host_page = fixture.space.host_page_size();
    Call::writable(fixture, capacity - host_page, host_page);
    let enter = Call::publish_entry(fixture, EXECUTION_ENTER, CACHE);
    // 直接把 shim_interwork_bridge_return 准入 JumpTables，跳过 EXECUTION_RETURN Arena 产物。
    let ret_pc = IMAGE + EXECUTION_RETURN as u64;
    let direct = crate::runtime::asm::interwork_bridge_return();
    fixture.arena.admit(Isa::A64, ret_pc, direct).unwrap();

    Call::write(fixture, STACK, &RESUME.to_le_bytes());
    fixture.publish_x64(CALLEE, &[0xcc]);
    fixture.publish_x64(CALLEE + 1, &[0xc3]);
    fixture.publish_x64(RESUME, &[0x0f, 0x05]);
    let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let bridge = ExecutionBridge {
        pc: CALLEE,
        seq: 0,
        target: TARGET,
        continuation: CALLEE + 1,
    };
    Call::write(
        fixture,
        CACHE + slot * size_of::<ExecutionBridge>() as u64,
        bridge.as_bytes(),
    );
    fixture.publish(TARGET, target_words);
    fixture.publish(STOP, &[0xd420_0000]);
    let mut caller = fixture.input(IMAGE);
    caller.gpr[0] = VIEW;
    caller.gpr[30] = STOP;
    caller.sp = capacity - 0x100;
    caller.window_size = capacity;
    (enter, caller)
}

fn verify_hot_return_cache() {
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
    let (enter, caller) = setup_direct_bridge(&mut fixture, &[ADD_X0_X0_X1, RET]);
    for _ in 0..2 {
        Call::write(&fixture, REGISTERS, bridge_registers().as_bytes());
        let mut state = caller.clone();
        let Stop::Fault(fault) = fixture.execute(&enter, &mut state) else {
            panic!("direct bridge return must reach caller BRK");
        };
        assert_eq!(
            (fault.signal(), state.pc, state.gpr[0]),
            (libc::SIGTRAP, STOP, ExecutionExit::Syscall as u64)
        );
        assert_eq!(
            Call::read::<ExecutionRegisters>(&fixture, REGISTERS).gpr[0],
            42
        );
    }
    // 替换 RESUME 为 add rax, 100; syscall：返回缓存槽必须失效并跟到新入口。
    fixture.publish_x64(RESUME, &[0x48, 0x83, 0xc0, 0x64, 0x0f, 0x05]);
    Call::write(&fixture, REGISTERS, bridge_registers().as_bytes());
    let mut state = caller.clone();
    let Stop::Fault(fault) = fixture.execute(&enter, &mut state) else {
        panic!("replaced continuation must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.pc, state.gpr[0]),
        (libc::SIGTRAP, STOP, ExecutionExit::Syscall as u64)
    );
    assert_eq!(
        Call::read::<ExecutionRegisters>(&fixture, REGISTERS).gpr[0],
        142
    );
}

fn verify_slow_pc_and_nzcv() {
    let mut fixture = Fixture::with_capacity(3 * CAPACITY);
    let (enter, caller) = setup_direct_bridge(&mut fixture, &[ADD_X0_X0_X1, SVC, RET]);
    let resume_a64 = fixture.publish(TARGET + 8, &[RET]);
    let mut state = caller.clone();
    assert_eq!(
        fixture.execute(&enter, &mut state),
        Stop::Boundary(ExitKind::Syscall)
    );
    // SAFETY: 夹具独占窗口且已安装信号处置。
    unsafe { Gate::park(&mut state) }.unwrap();
    let mut sentry = Frame::new(Isa::A64);
    sentry.gpr = state.gpr;
    sentry.sp = state.sp;
    sentry.flags = (state.flags & !Frame::NZCV_MASK) | 0x6000_0000;
    sentry.tls = state.tls;
    sentry.q = state.q;
    sentry.fpcr = state.fpcr;
    sentry.fpsr = state.fpsr;
    sentry.window_size = state.window_size;
    // SAFETY: 尚无执行者，去掉 STATE 写权限迫使 shim_bridge_return_guarded 故障转 _slow。
    let host_page = fixture.space.host_page_size();
    unsafe { fixture.space.protect(STATE, host_page, libc::PROT_READ) }.unwrap();
    assert_eq!(
        fixture.execute(&resume_a64, &mut sentry),
        Stop::Boundary(ExitKind::ExecutionReturn)
    );
    assert_eq!(
        (sentry.isa(), sentry.pc, sentry.flags & Frame::NZCV_MASK),
        (Isa::A64, IMAGE + EXECUTION_RETURN as u64, 0x6000_0000)
    );

    // execution_binding[0] != 0 且 ic_count != 0 时同样恢复 Frame.pc 并保 NZCV。
    let mut ic_frame = state.clone();
    ic_frame.execution_binding[0] = IMAGE + EXECUTION_RETURN as u64;
    ic_frame.ic_count = 1;
    ic_frame.flags = (state.flags & !Frame::NZCV_MASK) | 0xa000_0000;
    assert_eq!(
        fixture.execute(&resume_a64, &mut ic_frame),
        Stop::Boundary(ExitKind::ExecutionReturn)
    );
    assert_eq!(
        (
            ic_frame.isa(),
            ic_frame.pc,
            ic_frame.flags & Frame::NZCV_MASK
        ),
        (Isa::A64, IMAGE + EXECUTION_RETURN as u64, 0xa000_0000)
    );
}

#[test]
fn direct_execution_return_uses_return_cache_and_restores_pc_on_slow_path() {
    let name = format!(
        "{}::direct_execution_return_uses_return_cache_and_restores_pc_on_slow_path",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    verify_hot_return_cache();
    verify_slow_pc_and_nzcv();
    Fixture::complete();
}

fn zero_view() -> ExecutionStateView {
    ExecutionStateView {
        registers: REGISTERS,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: EXECUTION_VIEW_ZERO_YMM | EXECUTION_VIEW_ZERO_X87,
        doorbell: 0,
    }
}

fn verify_sticky_skip_and_mmx(
    fixture: &mut Fixture,
    enter: &Arc<Executable>,
    features: &AtomicU32,
) {
    Call::write(fixture, VIEW, zero_view().as_bytes());
    let caller_loop = fixture.switch_loop(IMAGE);
    let mut state = fixture.input(CALLER);
    state.window_size = CAPACITY as u64;
    state.x64_features = std::ptr::from_ref(features) as u64;
    state.gpr[19] = 8;
    state.gpr[20] = VIEW;
    state.q[16..32].fill([0xaa; 16]);
    state.x87.fill([0xbb; 16]);
    state.x64_dirty = u32::from(Frame::X64_DIRTY_ALL);
    let Stop::Fault(fault) = fixture.execute(&caller_loop, &mut state) else {
        panic!("sticky skip switch loop must reach final BRK");
    };
    assert_eq!(
        (fault.signal(), state.pc),
        (libc::SIGTRAP, Fixture::SWITCH_STOP)
    );
    assert_eq!(
        state.x87, [[0; 16]; 8],
        "dirty Frame.x87 must be flushed to zero"
    );
    assert_eq!(state.x64_dirty & u32::from(Frame::X64_DIRTY_X87), 0);
    assert_eq!(
        Call::read::<ExecutionRegisters>(fixture, REGISTERS).gpr[0],
        8
    );

    // FTW == 0xffff 且 MMX 非零（xta64 不设 ZERO_X87）：完整保留全部 8 个 MMX 寄存器。
    let mmx_view = ExecutionStateView {
        flags: EXECUTION_VIEW_ZERO_YMM,
        ..zero_view()
    };
    Call::write(fixture, VIEW, mmx_view.as_bytes());
    Call::write(fixture, REGISTERS, Call::registers(0).as_bytes());
    let mut mmx_fp = ExecutionFloatingPoint::default();
    for (index, slot) in mmx_fp.values.iter_mut().enumerate() {
        slot[..8].copy_from_slice(&(0x1122_3344_5566_7700u64 + index as u64).to_le_bytes());
    }
    Call::write(fixture, FLOATING, mmx_fp.as_bytes());
    let mut state = Call::caller(fixture);
    state.x64_features = std::ptr::from_ref(features) as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("MMX round trip must reach caller BRK");
    };
    assert_eq!((fault.signal(), state.pc), (libc::SIGTRAP, LAST));
    assert_eq!(
        Call::read::<ExecutionFloatingPoint>(fixture, FLOATING),
        mmx_fp
    );
}

fn verify_avx256_and_x87_override(
    fixture: &mut Fixture,
    enter: &Arc<Executable>,
    features: &AtomicU32,
) {
    // FEATURE_YMM 置位后，即使 view.flags 仍带 ZERO_YMM，AVX256 写回与读回仍无损。
    features.store(u32::from(Frame::X64_FEATURE_YMM), Ordering::Release);
    Call::write(fixture, VIEW, zero_view().as_bytes());
    Call::write(
        fixture,
        FLOATING,
        ExecutionFloatingPoint::default().as_bytes(),
    );
    let ymm_data_addr = STATE + 0x700;
    let mut ymm_pattern = [0u8; 32];
    ymm_pattern[..16].fill(0x33);
    ymm_pattern[16..].fill(0xde);
    Call::write(fixture, ymm_data_addr, &ymm_pattern);
    let avx_load_pc = CALLEE + 0x100;
    fixture.publish_x64(avx_load_pc, &[0xc5, 0xfe, 0x6f, 0x00, 0x0f, 0x05]); // vmovdqu ymm0, [rax]; syscall
    let mut regs = ExecutionRegisters {
        pc: avx_load_pc,
        ..ExecutionRegisters::default()
    };
    regs.gpr[0] = ymm_data_addr;
    Call::write(fixture, REGISTERS, regs.as_bytes());
    let mut state = Call::caller(fixture);
    state.x64_features = std::ptr::from_ref(features) as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("AVX256 load must reach caller BRK");
    };
    assert_eq!((fault.signal(), state.pc), (libc::SIGTRAP, LAST));
    let out: ExecutionRegisters = Call::read(fixture, REGISTERS);
    assert_eq!((out.vectors[0], out.vectors[16]), ([0x33; 16], [0xde; 16]));

    let extract_pc = CALLEE + 0x140;
    fixture.publish_x64(
        extract_pc,
        &[0xc4, 0xe3, 0x7d, 0x19, 0xc1, 0x01, 0x0f, 0x05],
    );
    let mut next_regs = out;
    next_regs.pc = extract_pc;
    Call::write(fixture, REGISTERS, next_regs.as_bytes());
    let mut state = Call::caller(fixture);
    state.x64_features = std::ptr::from_ref(features) as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("vextractf128 must reach caller BRK");
    };
    assert_eq!((fault.signal(), state.pc), (libc::SIGTRAP, LAST));
    assert_eq!(
        Call::read::<ExecutionRegisters>(fixture, REGISTERS).vectors[1],
        [0xde; 16]
    );

    // FEATURE_X87 置位后，即使 view.flags 仍带 ZERO_X87，x87 fld1 仍完整写回。
    features.fetch_or(u32::from(Frame::X64_FEATURE_X87), Ordering::Release);
    let x87_pc = CALLEE + 0x180;
    fixture.publish_x64(x87_pc, &[0xd9, 0xe8, 0x0f, 0x05]); // fld1; syscall
    Call::write(
        fixture,
        REGISTERS,
        ExecutionRegisters {
            pc: x87_pc,
            ..ExecutionRegisters::default()
        }
        .as_bytes(),
    );
    Call::write(
        fixture,
        FLOATING,
        ExecutionFloatingPoint::default().as_bytes(),
    );
    let mut state = Call::caller(fixture);
    state.x64_features = std::ptr::from_ref(features) as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("x87 fld1 must reach caller BRK");
    };
    assert_eq!((fault.signal(), state.pc), (libc::SIGTRAP, LAST));
    let fp_out: ExecutionFloatingPoint = Call::read(fixture, FLOATING);
    let top = ((fp_out.status >> 27) & 7) as usize;
    assert_eq!(top, 7);
    assert_eq!(
        (
            u64::from_le_bytes(fp_out.values[top][..8].try_into().unwrap()),
            u16::from_le_bytes(fp_out.values[top][8..10].try_into().unwrap()),
        ),
        (0x8000_0000_0000_0000, 0x3fff)
    );
}

fn verify_mxcsr_fpcr_on_leave_and_callback(
    fixture: &mut Fixture,
    enter: &Arc<Executable>,
    features: &AtomicU32,
) {
    // MXCSR.FTZ=1 + RTZ=3（0xdf80 -> FPCR=0x01c0_0000 != caller FPCR 0x0040_0000）。
    let ftz_fp = ExecutionFloatingPoint {
        mxcsr: 0xdf80,
        ..ExecutionFloatingPoint::default()
    };
    Call::write(fixture, FLOATING, ftz_fp.as_bytes());
    Call::write(fixture, REGISTERS, Call::registers(5).as_bytes());
    let mut state = Call::caller(fixture);
    state.x64_features = std::ptr::from_ref(features) as u64;
    let caller_fpcr = state.fpcr;
    assert_eq!(caller_fpcr, 0x0040_0000);
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("FTZ MXCSR leave must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.pc, state.fpcr),
        (libc::SIGTRAP, LAST, caller_fpcr)
    );

    let call_entry = Call::publish_entry(fixture, EXECUTION_CALL, 0);
    let cb_ret_pc = IMAGE + EXECUTION_CALLBACK_RETURN as u64;
    fixture.publish_source(
        Source::for_execution_entry(cb_ret_pc, Call::binding(EXECUTION_CALLBACK_RETURN, 0))
            .unwrap(),
    );
    let cb_pc = CALLEE + 0x200;
    let cb_stack = STATE + 0x900;
    Call::write(fixture, cb_stack, &0xdf80u32.to_le_bytes());
    // ldmxcsr [rsp + 8]; mov eax, 99; ret
    fixture.publish_x64(
        cb_pc,
        &[0x0f, 0xae, 0x54, 0x24, 0x08, 0xb8, 99, 0, 0, 0, 0xc3],
    );
    let mut cb_regs = ExecutionRegisters::default();
    cb_regs.gpr[4] = cb_stack;
    Call::write(fixture, REGISTERS, cb_regs.as_bytes());
    Call::write(
        fixture,
        FLOATING,
        ExecutionFloatingPoint::default().as_bytes(),
    );
    let mut cb_state = fixture.input(IMAGE + EXECUTION_CALL as u64);
    cb_state.gpr[0] = cb_pc;
    cb_state.gpr[1] = VIEW;
    cb_state.gpr[30] = LAST;
    cb_state.window_size = CAPACITY as u64;
    cb_state.x64_features = std::ptr::from_ref(features) as u64;
    let Stop::Fault(fault) = fixture.execute(&call_entry, &mut cb_state) else {
        panic!("FTZ MXCSR callback_return must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            cb_state.pc,
            cb_state.gpr[0],
            cb_state.gpr[1],
            cb_state.fpcr
        ),
        (
            libc::SIGTRAP,
            LAST,
            ExecutionExit::Returned as u64,
            99,
            caller_fpcr
        )
    );
    assert_eq!(
        Call::read::<ExecutionFloatingPoint>(fixture, FLOATING).mxcsr,
        0xdf80
    );
}

#[test]
fn sticky_zero_ymm_and_x87_skip_preserve_mmx_avx256_x87_and_mxcsr_fpcr() {
    let name = format!(
        "{}::sticky_zero_ymm_and_x87_skip_preserve_mmx_avx256_x87_and_mxcsr_fpcr",
        module_path!().split_once("::native::").unwrap().1
    );
    if Fixture::child(&name) {
        return;
    }
    let mut fixture = Fixture::new();
    let features = AtomicU32::new(0);
    let enter = Call::prepare(&mut fixture, &Call::registers(0));
    fixture.publish_x64(CALLEE, &X64_CODE);
    fixture.publish_x64(CALLEE + X64_CODE.len() as u64, &[0xeb, 0xf8]); // jmp CALLEE

    verify_sticky_skip_and_mmx(&mut fixture, &enter, &features);
    verify_avx256_and_x87_override(&mut fixture, &enter, &features);
    verify_mxcsr_fpcr_on_leave_and_callback(&mut fixture, &enter, &features);
    drop(fixture);
    Fixture::complete();
}
