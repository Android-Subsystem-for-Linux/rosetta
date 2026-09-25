//! 一条 Rust worker 原生线程消费原版 systrap 队列：同上下文直返，换上下文全帧进入。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use a64shim::{probe_abi as abi, rosetta_worker_register_code, rosetta_worker_start};

#[unsafe(naked)]
unsafe extern "C" fn guest_a() -> ! {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "mov x8, #172", "svc #0", "brk #0",);
}

#[unsafe(naked)]
unsafe extern "C" fn guest_b() -> ! {
    core::arch::naked_asm!("mrs x9, tpidr_el0", "mov x8, #172", "svc #0", "brk #0",);
}

fn map(bytes: usize) -> *mut c_void {
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(ptr, libc::MAP_FAILED);
    ptr
}

fn word(ptr: *mut u32) -> &'static AtomicU32 {
    unsafe { AtomicU32::from_ptr(ptr) }
}

fn enqueue(queue: *mut abi::context_queue, ctx: *mut abi::thread_context, id: u32, seq: u32) {
    word(unsafe { ptr::addr_of_mut!((*ctx).state) })
        .store(abi::context_state_CONTEXT_STATE_NONE, Ordering::Release);
    let ring = unsafe { ptr::addr_of_mut!((*queue).ringbuffer).cast::<u64>() };
    unsafe { AtomicU64::from_ptr(ring.add(seq as usize)) }
        .store((u64::from(seq) << 32) | u64::from(id), Ordering::Release);
    word(unsafe { ptr::addr_of_mut!((*queue).num_active_contexts) }).fetch_add(1, Ordering::AcqRel);
    word(unsafe { ptr::addr_of_mut!((*queue).end) }).store(seq + 1, Ordering::Release);
    word(unsafe { ptr::addr_of_mut!((*queue).num_threads_to_wakeup) })
        .fetch_add(1, Ordering::AcqRel);
}

fn wait_trap(ctx: *mut abi::thread_context) {
    let state = word(unsafe { ptr::addr_of_mut!((*ctx).state) });
    let deadline = Instant::now() + Duration::from_secs(8);
    while state.load(Ordering::Acquire) != abi::context_state_CONTEXT_STATE_SYSCALL_TRAP {
        assert!(Instant::now() < deadline, "等待 systrap syscall 上行超时");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn main() {
    let stride = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
    let queue_bytes = core::mem::size_of::<abi::context_queue>();
    let context_bytes = stride * (abi::MAX_GUEST_CONTEXTS as usize + 1);
    let queue = map(queue_bytes).cast::<abi::context_queue>();
    let contexts = map(context_bytes).cast::<u8>();
    let id = 7u32;
    let ctx = unsafe {
        contexts
            .add(id as usize * stride)
            .cast::<abi::thread_context>()
    };
    let mut guest_stack = vec![0u8; 128 * 1024].into_boxed_slice();
    let stack_top = ((guest_stack.as_mut_ptr() as usize + guest_stack.len()) & !15) as u64;
    unsafe {
        for index in 0..31 {
            (*ctx).ptregs.regs[index] = 0x100 + index as u64;
        }
        (*ctx).ptregs.regs[18] = 0x118;
        (*ctx).ptregs.sp = stack_top;
        (*ctx).ptregs.pc = guest_a as *const () as u64;
        (*ctx).ptregs.pstate = 0x4000_0000;
        (&mut (*ctx).fpstate)[..4].copy_from_slice(&(1u32 << 27).to_le_bytes());
        (&mut (*ctx).fpstate)[4..8].copy_from_slice(&(1u32 << 22).to_le_bytes());
        (*ctx).fpstate[8] = 0x44;
        (*ctx).fpstate[8 + 31 * 16] = 0x55;
        (*ctx).tls = 0xbeef;
    }
    assert_eq!(
        unsafe {
            rosetta_worker_start(queue.cast(), queue_bytes, contexts.cast(), context_bytes, 1)
        },
        0
    );
    assert_eq!(
        rosetta_worker_register_code(guest_a as *const () as u64, 20),
        0
    );
    assert_eq!(
        rosetta_worker_register_code(guest_b as *const () as u64, 16),
        0
    );

    enqueue(queue, ctx, id, 0);
    wait_trap(ctx);
    assert_eq!(unsafe { (*ctx).ptregs.pc }, guest_a as *const () as u64 + 8);
    assert_eq!(unsafe { (*ctx).tls }, 0xbeef);
    unsafe { (*ctx).ptregs.regs[0] = 101 };

    enqueue(queue, ctx, id, 1);
    wait_trap(ctx);
    assert_eq!(
        unsafe { (*ctx).ptregs.pc },
        guest_a as *const () as u64 + 16
    );
    assert_eq!(unsafe { (*ctx).ptregs.regs[0] }, 101);
    unsafe {
        (*ctx).ptregs.regs[0] = 202;
        (*ctx).ptregs.regs[19] = 0x313;
        (*ctx).ptregs.pc = guest_b as *const () as u64;
        (*ctx).tls = 0xcafe;
    }

    enqueue(queue, ctx, id, 2);
    wait_trap(ctx);
    assert_eq!(
        unsafe { (*ctx).ptregs.pc },
        guest_b as *const () as u64 + 12
    );
    assert_eq!(unsafe { (*ctx).ptregs.regs[0] }, 202);
    assert_eq!(unsafe { (*ctx).ptregs.regs[9] }, 0xcafe);
    assert_eq!(unsafe { (*ctx).ptregs.regs[18] }, 0x118);
    assert_eq!(unsafe { (*ctx).ptregs.regs[19] }, 0x313);
    assert_eq!(unsafe { (*ctx).fpstate[8] }, 0x44);
    assert_eq!(unsafe { (*ctx).fpstate[8 + 31 * 16] }, 0x55);
    println!("systrap queue: direct syscall, context switch, TLS and FPSIMD passed");
    std::process::exit(0);
}
