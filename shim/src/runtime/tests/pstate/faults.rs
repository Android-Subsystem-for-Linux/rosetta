//! 真实同步故障保留 guest opaque PSTATE，不把故障返回寄存器当正常 NZCV。

use super::*;

#[test]
fn defined_memory_fault_state_preserves_full_guest_pstate_on_public_entry() {
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(mapping, libc::MAP_FAILED);
    assert_eq!(mapping as usize % page, 0);
    let mut thread = ExecutionThread::new().unwrap();
    for opaque in OPAQUE {
        for source in [0xf940_0021u32, 0xf900_0020] {
            let code = executable(Isa::A64, &source.to_le_bytes());
            let mut state = input(opaque);
            state.gpr[1] = 32; // load 的目的也是 base，原值是架构 defined 状态。
            let expected = state.clone();
            let recovery = code.decode_recovery().unwrap();
            let memory: Vec<_> = recovery
                .state_points()
                .iter()
                .filter(|point| point.memory)
                .collect();
            assert_eq!(memory.len(), 1);
            assert_eq!(memory[0].end - memory[0].start, 4);
            let Stop::Fault(fault) =
                unsafe { thread.run(&code, &mut state, mapping as u64) }.unwrap()
            else {
                panic!("expected PROT_NONE access fault")
            };
            assert_eq!((fault.signal(), fault.address()), (libc::SIGSEGV, 32));
            assert_eq!(
                fault.native_pc,
                Some(
                    code.mapping.execute.as_ptr() as u64
                        + code.offset as u64
                        + u64::from(memory[0].start)
                )
            );
            assert_frame(&state, &expected);
            assert_eq!(state.flags & !NZCV, opaque);
        }
    }
    assert_eq!(unsafe { libc::munmap(mapping, page) }, 0);
}
