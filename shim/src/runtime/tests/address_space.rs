//! 实际最终 A64 访存使用 guest 窗口；解除映射后逐字段验证精确故障现场。
use super::*;
use crate::runtime::{files::Table, memory::AddressSpace};

#[test]
fn generated_guest_load_uses_the_projection_and_faults_precisely_after_unmap() {
    let mut space = AddressSpace::new(
        4 * 4096,
        1 << 47..(1 << 47) + 2 * 4096,
        Arc::new(Table::default()),
    )
    .unwrap();
    let base = space.window_base().unwrap();
    let code = executable(Isa::A64, &0xf940_0020u32.to_le_bytes()); // ldr x0,[x1]
    let mut thread = ExecutionThread::new().unwrap();
    let logical = 4096 + 24;
    let host = space.host_address(logical, 8).unwrap();
    let arguments = [
        4096,
        4096,
        (libc::PROT_READ | libc::PROT_WRITE) as u64,
        (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
        u64::MAX,
        0,
    ];
    assert_eq!(unsafe { space.map(arguments) }.unwrap(), 4096);
    unsafe { (host as *mut u64).write(0xf92a_47c5_36e1_b08d) };
    let initial = || {
        let mut state = frame(Isa::A64);
        state.gpr[1] = logical;
        state.flags = 0x2468_ace0_95a3_6c17;
        state
    };
    let mut state = initial();
    let mut expected = state.clone();
    expected.gpr[0] = 0xf92a_47c5_36e1_b08d;
    expected.pc = 0x1004;
    expected.window_base = base;
    assert_eq!(
        unsafe { thread.run(&code, &mut state, base) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, expected);
    unsafe { space.unmap(4096, 4096) }.unwrap();
    assert!(space.mapping(logical).unwrap().is_none());
    state = initial();
    expected = state.clone();
    expected.pc = 0x1000;
    expected.window_base = base;
    let Stop::Fault(fault) = unsafe { thread.run(&code, &mut state, base) }.unwrap() else {
        panic!("unmapped logical memory must fault on the actual generated load")
    };
    // 同进程、同线程、同 VA 的原生参照；厂商 SPF 内核对 PROT_NONE
    // 也可能报告 MAPERR，不能把 ACCERR 当成所有内核的固定答案。
    let native = super::context_faults::native::reference(false, host as *mut u8, 0).unwrap();
    assert_eq!(native.pc, native.expected_pc);
    assert_eq!(native.address, host);
    assert_eq!((fault.signal(), fault.code()), (native.signal, native.code));
    assert_eq!(fault.address(), logical);
    let memory_points: Vec<_> = code
        .artifact()
        .state_points()
        .iter()
        .filter(|point| point.memory)
        .collect();
    assert_eq!(memory_points.len(), 1);
    assert_eq!(
        fault.native_pc,
        Some(
            code.mapping.execute.as_ptr() as u64
                + code.offset as u64
                + u64::from(memory_points[0].start)
        )
    );
    assert_eq!(state, expected);
    assert_eq!(space.window_base().unwrap(), base);
    assert_eq!(space.host_address(logical, 8).unwrap(), host);
    assert_eq!(unsafe { space.map(arguments) }.unwrap(), 4096);
    state = initial();
    expected = state.clone();
    expected.gpr[0] = 0;
    expected.pc = 0x1004;
    expected.window_base = base;
    assert_eq!(
        unsafe { thread.run(&code, &mut state, base) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, expected);
}
