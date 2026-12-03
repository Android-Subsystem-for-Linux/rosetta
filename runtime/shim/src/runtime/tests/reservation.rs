//! 地址窗口保护带由真实生成码触发故障，不靠逐访存边界检查。
use super::*;
use crate::runtime::memory::Reservation;

#[test]
fn guest_accesses_fault_at_both_guards_and_after_reset_without_losing_the_window() {
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let mut window = Reservation::new(2 * page).unwrap();
    let base = window.base();
    let code = executable(Isa::A64, &0xf940_0020u32.to_le_bytes()); // ldr x0,[x1]
    let mut thread = ExecutionThread::new().unwrap();
    let check_fault = |thread: &mut ExecutionThread, logical: u64| {
        let mut state = frame(Isa::A64);
        state.gpr[1] = logical;
        state.flags = 0x2468_ace0_95a3_6c17;
        let mut expected = state.clone();
        expected.pc = 0x1000;
        expected.window_base = base;
        let Stop::Fault(fault) = unsafe { thread.run(&code, &mut state, base) }.unwrap() else {
            panic!("reserved PROT_NONE memory must fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(fault.address(), logical);
        let recovery = code.decode_recovery().unwrap();
        let memory_pc = recovery
            .state_points()
            .iter()
            .find(|point| point.memory)
            .expect("one actual guest load");
        assert_eq!(
            fault.native_pc,
            Some(
                code.mapping.execute.as_ptr() as u64
                    + code.offset as u64
                    + u64::from(memory_pc.start)
            )
        );
        assert_eq!(state, expected);
    };
    check_fault(&mut thread, 0u64.wrapping_sub(page as u64));
    check_fault(&mut thread, window.capacity() as u64);
    check_fault(&mut thread, 0);
    if let Err(error) = unsafe {
        window.replace(
            0,
            page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            None,
            0,
        )
    } {
        std::mem::forget(window);
        panic!("mapping failed without a safe Drop guarantee: {error}");
    }
    unsafe { (base as *mut u64).write(0x5a1e_9d63_7b04_28cf) };
    let mut state = frame(Isa::A64);
    state.gpr[1] = 0;
    let mut expected = state.clone();
    expected.gpr[0] = 0x5a1e_9d63_7b04_28cf;
    expected.pc = 0x1004;
    expected.window_base = base;
    assert_eq!(
        unsafe { thread.run(&code, &mut state, base) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, expected);
    if let Err(error) = unsafe { window.reset(0, page) } {
        std::mem::forget(window);
        panic!("reset failed without a safe Drop guarantee: {error}");
    }
    assert_eq!(window.base(), base);
    check_fault(&mut thread, 0);
    check_fault(&mut thread, 0u64.wrapping_sub(page as u64));
    check_fault(&mut thread, window.capacity() as u64);
}
