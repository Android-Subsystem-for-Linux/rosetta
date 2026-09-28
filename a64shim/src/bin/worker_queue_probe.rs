//! 一条 Rust worker 原生线程消费原版 systrap 队列：同上下文直返，换上下文全帧进入。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use a64shim::{
    guest_memory, probe_abi as abi, rosetta_guest_window, rosetta_worker_register_code,
    rosetta_worker_start, rosetta_worker_start_from_fds,
};

#[unsafe(naked)]
unsafe extern "C" fn guest_a() -> ! {
    core::arch::naked_asm!(
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_register_offset() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x13, x14]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_ld1() -> ! {
    core::arch::naked_asm!(
        "ld1 {{v0.16b}}, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_ld1_post() -> ! {
    core::arch::naked_asm!(
        "ld1 {{v0.16b}}, [x13], #16",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_ld1_post_register() -> ! {
    core::arch::naked_asm!(
        "ld1 {{v0.16b}}, [x13], x14",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_ld2() -> ! {
    core::arch::naked_asm!(
        "ld2 {{v0.16b, v1.16b}}, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_ld1_two() -> ! {
    core::arch::naked_asm!(
        "ld1 {{v0.16b, v1.16b}}, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_lane() -> ! {
    core::arch::naked_asm!(
        "ld1 {{v0.b}}[0], [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_spin() -> ! {
    core::arch::naked_asm!("1: add x0, x0, #1", "b 1b");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_sp_arith() -> ! {
    core::arch::naked_asm!(
        "mov x12, sp",
        "and sp, x12, #0xfffffffffffffff0",
        "mov x13, sp",
        "mov x8, #172",
        "svc #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_sp_extended() -> ! {
    core::arch::naked_asm!(
        "mov x1, #8",
        "sub x12, sp, x1",
        "cmp sp, x12",
        "mov x8, #172",
        "svc #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_vector_store() -> ! {
    core::arch::naked_asm!(
        "str q0, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_vector_unscaled() -> ! {
    core::arch::naked_asm!(
        "stur q0, [x13, #-16]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_dc_zva() -> ! {
    core::arch::naked_asm!(
        "dc zva, x13",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_dest_x16() -> ! {
    core::arch::naked_asm!(
        "ldr x16, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_base_x16() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x16]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_base_fp() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x29]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_base_lr() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x30]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_sp() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [sp]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_store() -> ! {
    core::arch::naked_asm!(
        "str x12, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_store_x16() -> ! {
    core::arch::naked_asm!(
        "str x16, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_adr() -> ! {
    core::arch::naked_asm!(
        "adr x14, 1f",
        "1: ldr x12, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_load_w() -> ! {
    core::arch::naked_asm!(
        "ldr w12, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_mem_load_b() -> ! {
    core::arch::naked_asm!(
        "ldrb w12, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair() -> ! {
    core::arch::naked_asm!(
        "ldp x12, x13, [x14]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair_pre() -> ! {
    core::arch::naked_asm!(
        "ldp x12, x13, [x14, #16]!",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair_post() -> ! {
    core::arch::naked_asm!(
        "ldp x12, x13, [x14], #16",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair_sp() -> ! {
    core::arch::naked_asm!(
        "ldp x12, x13, [sp, #-16]!",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair_store() -> ! {
    core::arch::naked_asm!(
        "stp x12, x13, [x14, #16]!",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_pair_q() -> ! {
    core::arch::naked_asm!(
        "ldp q0, q1, [x14]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_unscaled() -> ! {
    core::arch::naked_asm!(
        "ldur x12, [x13, #-8]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_preindex() -> ! {
    core::arch::naked_asm!(
        "ldr x12, [x13, #8]!",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_postindex() -> ! {
    core::arch::naked_asm!(
        "str x12, [x13], #8",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_atomic() -> ! {
    core::arch::naked_asm!(
        "1: ldxr x12, [x13]",
        "add x12, x12, #1",
        "stxr w14, x12, [x13]",
        "cbnz w14, 1b",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_atomic_branch() -> ! {
    core::arch::naked_asm!(
        "1: ldaxr x12, [x13]",
        "cmp x12, x14",
        "b.ne 1b",
        "add x12, x12, #1",
        "stxr w15, x12, [x13]",
        "cbnz w15, 1b",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_atomic_glibc() -> ! {
    core::arch::naked_asm!(
        "mov w16, #0",
        "mov w1, #1",
        "1: ldaxr w0, [x2]",
        "cmp w0, w16",
        "b.ne 2f",
        "stxr w17, w1, [x2]",
        "cbnz w17, 1b",
        "2: mov x8, #172",
        "svc #0",
        "brk #0",
        "3: b 3b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_atomic_retry() -> ! {
    core::arch::naked_asm!(
        "mov x15, #0",
        "mov w16, #0",
        "mov w1, #1",
        "1: ldaxr w0, [x2]",
        "cmp w0, w16",
        "b.ne 3f",
        "cbnz x15, 2f",
        "clrex",
        "mov x15, #1",
        "2: stxr w17, w1, [x2]",
        "cbnz w17, 1b",
        "3: mov x8, #172",
        "svc #0",
        "brk #0",
        "4: b 4b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_a_swp() -> ! {
    core::arch::naked_asm!(
        ".arch armv8.2-a+lse",
        "swp x12, x14, [x13]",
        "mov x8, #172",
        "svc #0",
        "br x11",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_b() -> ! {
    core::arch::naked_asm!(
        "mrs x9, tpidr_el0",
        "mov x8, #172",
        "svc #0",
        "brk #0",
        "1: b 1b",
    );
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

fn map_guest_code(logical: u64, source: *const u32, words: usize) -> u64 {
    let host = guest_memory::host_address(logical, 4096).unwrap();
    let page = unsafe {
        libc::mmap(
            host as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(page as u64, host);
    unsafe { ptr::copy_nonoverlapping(source, page.cast::<u32>(), words) };
    assert_eq!(
        unsafe { libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    host
}

fn map_guest_data(logical: u64, value: u64) {
    let host = guest_memory::host_address(logical, 4096).unwrap();
    let page = unsafe {
        libc::mmap(
            host as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(page as u64, host);
    unsafe { page.cast::<u64>().write(value) };
}

fn map_guest_data_shared(logical: u64, value: u64) {
    let host = guest_memory::host_address(logical, 4096).unwrap();
    let (fd, first) = map_shared(4096);
    let page = unsafe {
        libc::mmap(host as *mut c_void, 4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED, fd, 0)
    };
    assert_eq!(page as u64, host);
    unsafe {
        page.cast::<u64>().write(value);
        assert_eq!(libc::munmap(first, 4096), 0);
        assert_eq!(libc::close(fd), 0);
    }
}

fn map_shared(bytes: usize) -> (i32, *mut c_void) {
    let name = b"rosetta-worker-probe\0";
    let fd =
        unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32 };
    assert!(fd >= 0);
    assert_eq!(unsafe { libc::ftruncate(fd, bytes as libc::off_t) }, 0);
    let mapping = unsafe {
        libc::mmap(
            ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    assert_ne!(mapping, libc::MAP_FAILED);
    (fd, mapping)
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
    // 对齐上游 wakeupSysmsgThread:递增后必须 FUTEX_WAKE;
    // worker 侧自 A1 起是无限期等待,不唤就不会醒。
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            ptr::addr_of_mut!((*queue).num_threads_to_wakeup),
            1, // FUTEX_WAKE
            1,
            0,
            0,
            0,
        );
    }
}

fn wait_state(ctx: *mut abi::thread_context, expected: u32) {
    let state = word(unsafe { ptr::addr_of_mut!((*ctx).state) });
    let deadline = Instant::now() + Duration::from_secs(8);
    while state.load(Ordering::Acquire) != expected {
        assert!(Instant::now() < deadline, "等待 systrap 上行状态超时");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_trap(ctx: *mut abi::thread_context) {
    wait_state(ctx, abi::context_state_CONTEXT_STATE_SYSCALL_TRAP);
}

#[repr(align(8))]
struct Control([u8; 24]);

fn send_map_fd(socket: i32, fd: i32) {
    let mut payload = 1u8;
    let mut iov = libc::iovec {
        iov_base: (&mut payload as *mut u8).cast(),
        iov_len: 1,
    };
    let mut control = Control([0; 24]);
    let header = unsafe { &mut *control.0.as_mut_ptr().cast::<libc::cmsghdr>() };
    header.cmsg_len = 20;
    header.cmsg_level = libc::SOL_SOCKET;
    header.cmsg_type = libc::SCM_RIGHTS;
    unsafe { control.0.as_mut_ptr().add(16).cast::<i32>().write(fd) };
    let mut message: libc::msghdr = unsafe { core::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    message.msg_controllen = 24;
    assert_eq!(unsafe { libc::sendmsg(socket, &message, 0) }, 1);
}

fn syscall_round_trip(
    request: *mut abi::syscall_sentry_message,
    response: *mut abi::syscall_stub_message,
    sequence: u32,
    sysno: u64,
    args: [u64; 6],
) -> i64 {
    let reply = unsafe { AtomicU64::from_ptr(ptr::addr_of_mut!((*response).ret)) };
    reply.store(u64::MAX, Ordering::Release);
    unsafe {
        (*request).sysno = sysno;
        (*request).args = args;
    }
    let state = word(unsafe { ptr::addr_of_mut!((*request).state) });
    state.store(sequence, Ordering::Release);
    unsafe {
        libc::syscall(libc::SYS_futex, state.as_ptr(), libc::FUTEX_WAKE, 1);
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(
            Instant::now() < deadline,
            "等待 systrap syscallThread 回复超时"
        );
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                state.as_ptr(),
                libc::FUTEX_WAIT,
                sequence,
                &timeout,
            );
        }
        if reply.load(Ordering::Acquire) != u64::MAX {
            break;
        }
    }
    reply.load(Ordering::Acquire) as i64
}

pub fn run() {
    #[cfg(all(feature = "queue-probes", feature = "direct-probes"))]
    compile_error!("队列映射探针与同址探针不能同时启用");
    #[cfg(feature = "direct-probes")]
    guest_memory::reserve_for_probe();
    let (host_base, _) = guest_memory::host_bounds().unwrap();
    let (_, logical_limit) = guest_memory::bounds().unwrap();
    println!("worker window base={host_base:#x} logical_limit={logical_limit:#x}");
    let mapped = cfg!(feature = "queue-probes");
    let mem_dest_x16 = std::env::args().any(|arg| arg == "--memory-dest-x16");
    let mem_base_x16 = std::env::args().any(|arg| arg == "--memory-base-x16");
    let mem_base_fp = std::env::args().any(|arg| arg == "--memory-base-fp");
    let mem_base_lr = std::env::args().any(|arg| arg == "--memory-base-lr");
    let mem_sp = std::env::args().any(|arg| arg == "--memory-sp");
    let mem_store = std::env::args().any(|arg| arg == "--memory-store");
    let mem_store_x16 = std::env::args().any(|arg| arg == "--memory-store-x16");
    let mem_adr = std::env::args().any(|arg| arg == "--memory-adr");
    let mem_load_w = std::env::args().any(|arg| arg == "--memory-load-w");
    let mem_load_b = std::env::args().any(|arg| arg == "--memory-load-b");
    let mem_pair = std::env::args().any(|arg| arg == "--memory-pair");
    let mem_pair_pre = std::env::args().any(|arg| arg == "--memory-pair-pre");
    let mem_pair_post = std::env::args().any(|arg| arg == "--memory-pair-post");
    let mem_pair_sp = std::env::args().any(|arg| arg == "--memory-pair-sp");
    let mem_pair_store = std::env::args().any(|arg| arg == "--memory-pair-store");
    let mem_pair_q = std::env::args().any(|arg| arg == "--memory-pair-q");
    let mem_unscaled = std::env::args().any(|arg| arg == "--memory-unscaled");
    let mem_preindex = std::env::args().any(|arg| arg == "--memory-preindex");
    let mem_postindex = std::env::args().any(|arg| arg == "--memory-postindex");
    let mem_atomic = std::env::args().any(|arg| arg == "--memory-atomic");
    let mem_atomic_branch = std::env::args().any(|arg| arg == "--memory-atomic-branch");
    let mem_atomic_glibc = std::env::args().any(|arg| arg == "--memory-atomic-glibc");
    let mem_atomic_retry = std::env::args().any(|arg| arg == "--memory-atomic-retry");
    let shared_data = std::env::args().any(|arg| arg == "--shared-data");
    let high_data = std::env::args().any(|arg| arg == "--high-data");
    assert!(!shared_data && !high_data || mem_atomic_glibc || mem_atomic_retry);
    let mem_swp = std::env::args().any(|arg| arg == "--memory-swp");
    let mem_fault = std::env::args().any(|arg| arg == "--memory-fault");
    let code_fault = std::env::args().any(|arg| arg == "--code-fault");
    let branch_code_fault = std::env::args().any(|arg| arg == "--branch-code-fault");
    let mem_bounds = std::env::args().any(|arg| arg == "--memory-bounds");
    let mem_unsupported = std::env::args().any(|arg| arg == "--memory-unsupported");
    let mem_struct_ld1 = std::env::args().any(|arg| arg == "--memory-struct-ld1");
    let mem_struct_two = std::env::args().any(|arg| arg == "--memory-struct-two");
    let mem_struct_ld2 = std::env::args().any(|arg| arg == "--memory-struct-ld2");
    let mem_struct_post = std::env::args().any(|arg| arg == "--memory-struct-post");
    let mem_struct_post_reg = std::env::args().any(|arg| arg == "--memory-struct-post-reg");
    let mem_reg_offset = std::env::args().any(|arg| arg == "--memory-reg-offset");
    let spin_interrupt = std::env::args().any(|arg| arg == "--spin-interrupt");
    let sp_arith = std::env::args().any(|arg| arg == "--sp-arith");
    let sp_extended = std::env::args().any(|arg| arg == "--sp-extended");
    let mem_vector_store = std::env::args().any(|arg| arg == "--memory-vector-store");
    let mem_vector_unscaled = std::env::args().any(|arg| arg == "--memory-vector-unscaled");
    let mem_dc_zva = std::env::args().any(|arg| arg == "--memory-dc-zva");
    let pair =
        mem_pair || mem_pair_pre || mem_pair_post || mem_pair_sp || mem_pair_store || mem_pair_q;
    let store = mem_store || mem_store_x16 || mem_postindex;
    assert!(
        usize::from(mem_dest_x16)
            + usize::from(mem_base_x16)
            + usize::from(mem_base_fp)
            + usize::from(mem_base_lr)
            + usize::from(mem_sp)
            + usize::from(mem_store)
            + usize::from(mem_store_x16)
            + usize::from(mem_adr)
            + usize::from(mem_load_w)
            + usize::from(mem_load_b)
            + usize::from(mem_pair)
            + usize::from(mem_pair_pre)
            + usize::from(mem_pair_post)
            + usize::from(mem_pair_sp)
            + usize::from(mem_pair_store)
            + usize::from(mem_pair_q)
            + usize::from(mem_unscaled)
            + usize::from(mem_preindex)
            + usize::from(mem_postindex)
            + usize::from(mem_atomic)
            + usize::from(mem_atomic_branch)
            + usize::from(mem_atomic_glibc)
            + usize::from(mem_atomic_retry)
            + usize::from(mem_swp)
            + usize::from(mem_fault)
            + usize::from(code_fault)
            + usize::from(branch_code_fault)
            + usize::from(mem_bounds)
            + usize::from(mem_unsupported)
            + usize::from(mem_struct_ld1)
            + usize::from(mem_struct_two)
            + usize::from(mem_struct_ld2)
            + usize::from(mem_struct_post)
            + usize::from(mem_struct_post_reg)
            + usize::from(mem_reg_offset)
            + usize::from(spin_interrupt)
            + usize::from(sp_arith)
            + usize::from(sp_extended)
            + usize::from(mem_vector_store)
            + usize::from(mem_vector_unscaled)
            + usize::from(mem_dc_zva)
            <= 1
    );
    let memory = std::env::args().any(|arg| arg == "--memory")
        || mem_dest_x16
        || mem_base_x16
        || mem_base_fp
        || mem_base_lr
        || mem_sp
        || store
        || mem_adr;
    let memory = memory
        || mem_load_w
        || mem_load_b
        || pair
        || mem_unscaled
        || mem_preindex
        || mem_atomic
        || mem_atomic_branch
        || mem_atomic_glibc
        || mem_atomic_retry
        || mem_swp
        || mem_fault;
    let memory = memory
        || mem_bounds
        || mem_unsupported
        || mem_reg_offset
        || mem_struct_ld1
        || mem_struct_two
        || mem_struct_ld2
        || mem_struct_post
        || mem_struct_post_reg
        || mem_vector_store
        || mem_vector_unscaled
        || mem_dc_zva;
    assert!(!memory || mapped);
    const DATA_VALUE: u64 = 0x1234_5678_9abc_def0;
    const DATA_VALUE2: u64 = 0x0fed_cba9_8765_4321;
    let expected_value = if mem_swp {
        DATA_VALUE2
    } else if mem_atomic {
        DATA_VALUE + 1
    } else if mem_load_b {
        DATA_VALUE & 0xff
    } else if mem_load_w {
        DATA_VALUE & 0xffff_ffff
    } else {
        DATA_VALUE
    };
    let data_logical = if high_data {
        logical_limit - 0x30000
    } else if mem_pair_sp {
        0x40ff0
    } else if mem_sp {
        0x41000
    } else {
        0x30000
    };
    if memory && !mem_fault && !mem_bounds && !mem_unsupported {
        let initial = if store || pair || mem_atomic_glibc || mem_atomic_retry { 0 } else { DATA_VALUE };
        if shared_data {
            map_guest_data_shared(data_logical & !4095, initial);
        } else {
            map_guest_data(data_logical & !4095, initial);
        }
        if mem_struct_two || mem_struct_ld2 {
            let host = guest_memory::host_address(data_logical, 32).unwrap();
            for index in 0..32usize {
                unsafe { *((host as *mut u8).add(index)) = (index + 1) as u8 };
            }
        }
        if mem_dc_zva {
            let dczid: u64;
            unsafe { core::arch::asm!("mrs {value}, dczid_el0", value = out(reg) dczid) };
            let line = 4u64 << (dczid & 15);
            assert!(line < 4096 && dczid & (1 << 4) == 0);
            let host = guest_memory::host_address(data_logical + line, 8).unwrap();
            unsafe { (host as *mut u64).write(DATA_VALUE2) };
        }
        if pair && !mem_pair_store && !mem_pair_q {
            let host = guest_memory::host_address(data_logical, 4096).unwrap();
            let offset = if mem_pair_pre { 16 } else { 0 };
            unsafe {
                ((host + offset) as *mut u64).write(DATA_VALUE);
                ((host + offset + 8) as *mut u64).write(DATA_VALUE2);
            }
        } else if mem_pair_q {
            let host = guest_memory::host_address(data_logical, 32).unwrap();
            for index in 0..32u8 {
                unsafe { ((host + u64::from(index)) as *mut u8).write(index.wrapping_add(1)) };
            }
        }
    }
    let tail_branch = !std::env::args().any(|arg| arg == "--no-tail-branch");
    let prefix_words = if mem_atomic {
        4
    } else if mem_adr {
        2
    } else if memory {
        1
    } else {
        0
    };
    let guest_a_words = if mem_atomic_retry {
        15
    } else if mem_atomic_branch {
        13
    } else if mem_atomic_glibc {
        11
    } else if spin_interrupt {
        2
    } else if sp_arith || sp_extended {
        6
    } else {
        (if tail_branch { 7 } else { 6 }) + prefix_words
    };
    let guest_b_words = if tail_branch { 5 } else { 4 };
    let guest_a_source = if mem_atomic_retry {
        guest_a_atomic_retry as *const u32
    } else if mem_atomic_glibc {
        guest_a_atomic_glibc as *const u32
    } else if mem_atomic_branch {
        guest_a_atomic_branch as *const u32
    } else if mem_struct_two {
        guest_a_mem_ld1_two as *const u32
    } else if mem_struct_ld2 {
        guest_a_mem_ld2 as *const u32
    } else if mem_struct_post_reg {
        guest_a_mem_ld1_post_register as *const u32
    } else if mem_struct_post {
        guest_a_mem_ld1_post as *const u32
    } else if mem_dc_zva {
        guest_a_dc_zva as *const u32
    } else if mem_vector_unscaled {
        guest_a_vector_unscaled as *const u32
    } else if mem_vector_store {
        guest_a_vector_store as *const u32
    } else if sp_extended {
        guest_sp_extended as *const u32
    } else if sp_arith {
        guest_sp_arith as *const u32
    } else if spin_interrupt {
        guest_spin as *const u32
    } else if mem_adr {
        guest_a_mem_adr as *const u32
    } else if mem_struct_ld1 {
        guest_a_mem_ld1 as *const u32
    } else if mem_reg_offset {
        guest_a_mem_register_offset as *const u32
    } else if mem_unsupported {
        guest_a_mem_lane as *const u32
    } else if mem_swp {
        guest_a_swp as *const u32
    } else if mem_atomic {
        guest_a_atomic as *const u32
    } else if mem_unscaled {
        guest_a_unscaled as *const u32
    } else if mem_preindex {
        guest_a_preindex as *const u32
    } else if mem_postindex {
        guest_a_postindex as *const u32
    } else if mem_pair_store {
        guest_a_pair_store as *const u32
    } else if mem_pair_q {
        guest_a_pair_q as *const u32
    } else if mem_pair_pre {
        guest_a_pair_pre as *const u32
    } else if mem_pair_post {
        guest_a_pair_post as *const u32
    } else if mem_pair_sp {
        guest_a_pair_sp as *const u32
    } else if mem_pair {
        guest_a_pair as *const u32
    } else if mem_load_w {
        guest_a_mem_load_w as *const u32
    } else if mem_load_b {
        guest_a_mem_load_b as *const u32
    } else if mem_dest_x16 {
        guest_a_mem_dest_x16 as *const u32
    } else if mem_base_fp {
        guest_a_mem_base_fp as *const u32
    } else if mem_base_lr {
        guest_a_mem_base_lr as *const u32
    } else if mem_base_x16 {
        guest_a_mem_base_x16 as *const u32
    } else if mem_sp {
        guest_a_mem_sp as *const u32
    } else if mem_store_x16 {
        guest_a_mem_store_x16 as *const u32
    } else if mem_store {
        guest_a_mem_store as *const u32
    } else if memory {
        guest_a_mem as *const u32
    } else {
        guest_a as *const u32
    };
    let (guest_a_pc, guest_b_pc) = if mapped {
        (
            if code_fault {
                guest_memory::host_address(0x10000, 4).unwrap()
            } else {
                map_guest_code(0x10000, guest_a_source, guest_a_words)
            },
            if branch_code_fault {
                guest_memory::host_address(0x20000, 4).unwrap()
            } else {
                map_guest_code(0x20000, guest_b as *const u32, guest_b_words)
            },
        )
    } else {
        (guest_a_source as u64, guest_b as *const () as u64)
    };
    let (guest_a_logical, guest_b_logical) = if mapped {
        (0x10000u64, 0x20000u64)
    } else {
        (guest_a_pc, guest_b_pc)
    };
    let by_fd = std::env::args().any(|arg| arg == "--fds");
    let stride = abi::ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as usize;
    let queue_bytes = core::mem::size_of::<abi::context_queue>();
    let context_bytes = stride * (abi::MAX_GUEST_CONTEXTS as usize + 1);
    let (queue_fd, queue_ptr) = if by_fd {
        map_shared(queue_bytes)
    } else {
        (-1, map(queue_bytes))
    };
    let (contexts_fd, contexts_ptr) = if by_fd {
        map_shared(context_bytes)
    } else {
        (-1, map(context_bytes))
    };
    let queue = queue_ptr.cast::<abi::context_queue>();
    let contexts = contexts_ptr.cast::<u8>();
    let id = 7u32;
    let ctx = unsafe {
        contexts
            .add(id as usize * stride)
            .cast::<abi::thread_context>()
    };
    let mut guest_stack = vec![0u8; 128 * 1024].into_boxed_slice();
    let stack_top = if mapped {
        0x41000 + if sp_arith { 8 } else { 0 }
    } else {
        ((guest_stack.as_mut_ptr() as usize + guest_stack.len()) & !15) as u64
    };
    let mut expected_fp = [0u8; 8 + 32 * 16];
    unsafe {
        for index in 0..31 {
            (*ctx).ptregs.regs[index] = 0x100 + index as u64;
        }
        (*ctx).ptregs.regs[18] = 0x118;
        (*ctx).ptregs.sp = stack_top;
        (*ctx).ptregs.pc = guest_a_logical;
        (*ctx).ptregs.regs[11] = if branch_code_fault {
            guest_b_logical
        } else {
            guest_a_logical + 12 + (prefix_words as u64 * 4)
        };
        if memory {
            (*ctx).ptregs.regs[13] = if mem_bounds {
                logical_limit + 8
            } else if mem_unscaled {
                data_logical + 8
            } else if mem_preindex {
                data_logical - 8
            } else {
                data_logical
            };
            if pair {
                (*ctx).ptregs.regs[14] = data_logical;
                if mem_pair_store {
                    (*ctx).ptregs.regs[12] = DATA_VALUE;
                    (*ctx).ptregs.regs[13] = DATA_VALUE2;
                }
            }
            if mem_reg_offset {
                (*ctx).ptregs.regs[14] = 0;
            }
            if mem_atomic_branch {
                (*ctx).ptregs.regs[14] = DATA_VALUE;
            }
            if mem_atomic_glibc || mem_atomic_retry {
                (*ctx).ptregs.regs[2] = data_logical;
            }
            if mem_struct_post_reg {
                (*ctx).ptregs.regs[14] = 16;
            }
            if mem_vector_unscaled {
                (*ctx).ptregs.regs[13] = data_logical + 16;
            }
            if mem_base_x16 {
                (*ctx).ptregs.regs[16] = data_logical;
            } else if mem_base_fp {
                (*ctx).ptregs.regs[29] = data_logical;
            } else if mem_base_lr {
                (*ctx).ptregs.regs[30] = data_logical;
            } else if mem_store_x16 {
                (*ctx).ptregs.regs[16] = DATA_VALUE;
            } else if mem_store || mem_postindex {
                (*ctx).ptregs.regs[12] = DATA_VALUE;
            } else if mem_swp {
                (*ctx).ptregs.regs[12] = DATA_VALUE2;
            }
        }
        (*ctx).ptregs.pstate = 0x4000_0000;
        (&mut (*ctx).fpstate)[..4].copy_from_slice(&(1u32 << 27).to_le_bytes());
        (&mut (*ctx).fpstate)[4..8].copy_from_slice(&(1u32 << 22).to_le_bytes());
        if mem_fault {
            for vector in 0..32usize {
                for byte in 0..16usize {
                    (*ctx).fpstate[8 + vector * 16 + byte] = (vector * 7 + byte) as u8;
                }
            }
        }
        (*ctx).fpstate[8] = 0x44;
        (*ctx).fpstate[8 + 31 * 16] = 0x55;
        expected_fp.copy_from_slice(&(&(*ctx).fpstate)[..8 + 32 * 16]);
        (*ctx).tls = 0xbeef;
    }
    if by_fd {
        let (syscall_fd, syscall_ptr) = map_shared(8192);
        let mut sockets = [-1i32; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                    0,
                    sockets.as_mut_ptr(),
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                rosetta_worker_start_from_fds(queue_fd, contexts_fd, syscall_fd, sockets[1], 1)
            },
            0
        );
        let mut guest_lo = 0;
        let mut guest_hi = 0;
        assert_eq!(
            unsafe { rosetta_guest_window(&mut guest_lo, &mut guest_hi) },
            0
        );
        assert!(guest_hi > guest_lo + 4096);
        let (map_fd, map_src) = map_shared(4096);
        unsafe { map_src.cast::<u32>().write(0xd65f_03c0) };
        send_map_fd(sockets[0], map_fd);
        let request = syscall_ptr.cast::<abi::syscall_sentry_message>();
        let response = unsafe {
            syscall_ptr
                .byte_add(4096)
                .cast::<abi::syscall_stub_message>()
        };
        let mapped = syscall_round_trip(
            request,
            response,
            1,
            libc::SYS_mmap as u64,
            [
                guest_lo,
                4096,
                (libc::PROT_READ | libc::PROT_EXEC) as u64,
                (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                map_fd as u64,
                0,
            ],
        );
        assert_eq!(mapped, guest_lo as i64);
        let host = guest_memory::host_address(guest_lo, 4096).unwrap();
        assert_eq!(unsafe { (host as *const u32).read() }, 0xd65f_03c0);
        assert_eq!(
            syscall_round_trip(
                request,
                response,
                2,
                libc::SYS_munmap as u64,
                [guest_lo, 4096, 0, 0, 0, 0],
            ),
            0
        );
    } else {
        assert_eq!(
            unsafe {
                rosetta_worker_start(queue.cast(), queue_bytes, contexts.cast(), context_bytes, 1)
            },
            0
        );
    }
    assert_eq!(
        rosetta_worker_register_code(guest_a_pc, guest_a_words as u64 * 4),
        0
    );
    assert_eq!(
        rosetta_worker_register_code(guest_b_pc, guest_b_words as u64 * 4),
        0
    );

    let sequence_shift = u32::from(mem_fault || code_fault);
    enqueue(queue, ctx, id, 0);
    if mem_atomic_glibc || mem_atomic_retry {
        wait_trap(ctx);
        let host = guest_memory::host_address(data_logical, 4).unwrap();
        assert_eq!(unsafe { (host as *const u32).read() }, 1);
        assert_eq!(unsafe { (*ctx).ptregs.regs[17] }, 0);
        if mem_atomic_retry {
            assert_eq!(unsafe { (*ctx).ptregs.regs[15] }, 1);
        }
        println!("systrap queue: glibc-style exclusive sequence made progress");
        std::process::exit(0);
    }
    if mem_atomic_branch {
        wait_trap(ctx);
        let host = guest_memory::host_address(data_logical, 8).unwrap();
        assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE + 1);
        assert_eq!(unsafe { (*ctx).ptregs.regs[15] }, 0);
        println!("systrap queue: cross-block exclusive sequence made progress");
        std::process::exit(0);
    }
    if mem_struct_two || mem_struct_ld2 {
        wait_trap(ctx);
        for index in 0..16usize {
            let first = if mem_struct_two {
                index + 1
            } else {
                2 * index + 1
            };
            let second = if mem_struct_two {
                index + 17
            } else {
                2 * index + 2
            };
            assert_eq!(unsafe { (*ctx).fpstate[8 + index] }, first as u8);
            assert_eq!(unsafe { (*ctx).fpstate[8 + 16 + index] }, second as u8);
        }
        println!("systrap queue: multi-vector structure load used the worker address offset");
        std::process::exit(0);
    }
    if mem_vector_unscaled {
        wait_trap(ctx);
        let host = guest_memory::host_address(data_logical, 16).unwrap();
        for index in 0..16usize {
            assert_eq!(
                unsafe { *((host as *const u8).add(index)) },
                expected_fp[8 + index]
            );
        }
        assert_eq!(unsafe { (*ctx).ptregs.regs[13] }, data_logical + 16);
        println!("systrap queue: unscaled SIMD Q store used the worker address offset");
        std::process::exit(0);
    }
    if sp_extended {
        wait_trap(ctx);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical + 20);
            assert_eq!((*ctx).ptregs.regs[12], stack_top - 8);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x2000_0000);
        }
        println!("systrap queue: extended SP arithmetic stayed logical");
        std::process::exit(0);
    }
    if mem_struct_ld1 || mem_struct_post || mem_struct_post_reg {
        wait_trap(ctx);
        assert_eq!(unsafe { (*ctx).fpstate[8] }, DATA_VALUE as u8);
        assert_eq!(unsafe { (*ctx).ptregs.sp }, stack_top);
        assert_eq!(
            unsafe { (*ctx).ptregs.regs[13] },
            data_logical
                + if mem_struct_post || mem_struct_post_reg {
                    16
                } else {
                    0
                }
        );
        println!("systrap queue: single-structure SIMD load used the worker address offset");
        std::process::exit(0);
    }
    if mem_dc_zva {
        wait_trap(ctx);
        let dczid: u64;
        unsafe { core::arch::asm!("mrs {value}, dczid_el0", value = out(reg) dczid) };
        let line = 4u64 << (dczid & 15);
        let host = guest_memory::host_address(data_logical, line + 8).unwrap();
        for index in 0..line as usize {
            assert_eq!(unsafe { *((host as *const u8).add(index)) }, 0);
        }
        assert_eq!(unsafe { *((host + line) as *const u64) }, DATA_VALUE2);
        println!("systrap queue: DC ZVA used the worker address offset");
        std::process::exit(0);
    }
    if mem_vector_store {
        wait_trap(ctx);
        let host = guest_memory::host_address(data_logical, 16).unwrap();
        for index in 0..16usize {
            assert_eq!(
                unsafe { *((host as *const u8).add(index)) },
                expected_fp[8 + index]
            );
        }
        assert_eq!(unsafe { (*ctx).ptregs.sp }, stack_top);
        println!("systrap queue: SIMD Q store used the worker address offset");
        std::process::exit(0);
    }
    if sp_arith {
        wait_trap(ctx);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical + 20);
            assert_eq!((*ctx).ptregs.regs[12], stack_top);
            assert_eq!((*ctx).ptregs.regs[13], stack_top & !15);
            assert_eq!((*ctx).ptregs.sp, stack_top & !15);
        }
        println!("systrap queue: guest SP read and write stayed logical");
        std::process::exit(0);
    }
    if spin_interrupt {
        let deadline = Instant::now() + Duration::from_secs(8);
        while unsafe { ptr::read_volatile(ptr::addr_of!((*ctx).acked_time)) } == 0 {
            assert!(Instant::now() < deadline, "worker 未领取自旋上下文");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        word(unsafe { ptr::addr_of_mut!((*ctx).interrupt) }).store(1, Ordering::Release);
        wait_state(ctx, abi::context_state_CONTEXT_STATE_FAULT);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            assert!((*ctx).ptregs.regs[0] > 0x100);
            for index in 1..31usize {
                let expected = if index == 11 {
                    guest_a_logical + 12
                } else if index == 18 {
                    0x118
                } else {
                    0x100 + index as u64
                };
                assert_eq!((*ctx).ptregs.regs[index], expected, "自旋中断现场 x{index}");
            }
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x4000_0000);
            assert_eq!(&(&(*ctx).fpstate)[..expected_fp.len()], &expected_fp);
            assert_eq!((*ctx).tls, 0xbeef);
            assert_eq!((*ctx).signo, i64::from(libc::SIGCHLD));
            assert_eq!(
                (*ctx).siginfo.__bindgen_anon_1.__bindgen_anon_1.si_signo,
                libc::SIGCHLD
            );
            (*ctx).interrupt = 0;
            (*ctx).signo = 0;
            (*ctx).siginfo = core::mem::zeroed();
            (*ctx).ptregs.pc = guest_b_logical;
        }
        enqueue(queue, ctx, id, 1);
        wait_trap(ctx);
        assert_eq!(unsafe { (*ctx).ptregs.pc }, guest_b_logical + 12);
        println!(
            "systrap queue: zero-syscall spin interrupted and resumed on another guest context"
        );
        std::process::exit(0);
    }
    if mem_bounds || mem_unsupported {
        wait_state(ctx, abi::context_state_CONTEXT_STATE_FAULT);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            for index in 0..31usize {
                let expected = if index == 11 {
                    guest_a_logical + 16
                } else if index == 13 {
                    if mem_bounds {
                        logical_limit + 8
                    } else {
                        data_logical
                    }
                } else if index == 18 {
                    0x118
                } else {
                    0x100 + index as u64
                };
                assert_eq!((*ctx).ptregs.regs[index], expected, "陷入现场 x{index}");
            }
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x4000_0000);
            assert_eq!(&(&(*ctx).fpstate)[..expected_fp.len()], &expected_fp);
            assert_eq!((*ctx).tls, 0xbeef);
            assert_eq!(
                (*ctx).signo,
                i64::from(if mem_bounds {
                    libc::SIGSEGV
                } else {
                    libc::SIGILL
                })
            );
            let common = &(*ctx).siginfo.__bindgen_anon_1.__bindgen_anon_1;
            assert_eq!(
                common._sifields._sigfault._addr as u64,
                if mem_bounds {
                    logical_limit + 8
                } else {
                    guest_a_logical
                }
            );
        }
        println!("systrap queue: transformed fault trap passed (bounds={mem_bounds})");
        std::process::exit(0);
    }
    if code_fault {
        wait_state(ctx, abi::context_state_CONTEXT_STATE_FAULT);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x4000_0000);
            assert_eq!((*ctx).tls, 0xbeef);
            assert_eq!((*ctx).signo, i64::from(libc::SIGSEGV));
            let common = &(*ctx).siginfo.__bindgen_anon_1.__bindgen_anon_1;
            assert_eq!(common._sifields._sigfault._addr as u64, guest_a_logical);
            assert_eq!((*ctx).err & (0x3f << 26), 0x20 << 26);
        }
        map_guest_code(0x10000, guest_a_source, guest_a_words);
        unsafe {
            (*ctx).signo = 0;
            (*ctx).siginfo = core::mem::zeroed();
            (*ctx).err = 0;
        }
        enqueue(queue, ctx, id, 1);
    }
    if mem_fault {
        wait_state(ctx, abi::context_state_CONTEXT_STATE_FAULT);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_a_logical);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            for index in 0..31usize {
                let expected = if index == 11 {
                    guest_a_logical + 16
                } else if index == 13 {
                    data_logical
                } else if index == 18 {
                    0x118
                } else {
                    0x100 + index as u64
                };
                assert_eq!((*ctx).ptregs.regs[index], expected, "故障现场 x{index}");
            }
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x4000_0000);
            assert_eq!(&(&(*ctx).fpstate)[..expected_fp.len()], &expected_fp);
            assert_eq!((*ctx).tls, 0xbeef);
            assert_eq!((*ctx).signo, i64::from(libc::SIGSEGV));
            let info = &(*ctx).siginfo.__bindgen_anon_1.__bindgen_anon_1;
            assert_eq!(info.si_signo, libc::SIGSEGV);
            assert_eq!(info.si_code, 1);
            assert_eq!(info._sifields._sigfault._addr as u64, data_logical);
            assert_eq!((*ctx).err & (0x3f << 26), 0x24 << 26);
        }
        map_guest_data(data_logical, DATA_VALUE);
        unsafe {
            (*ctx).signo = 0;
            (*ctx).siginfo = core::mem::zeroed();
            (*ctx).err = 0;
        }
        enqueue(queue, ctx, id, 1);
    }
    wait_trap(ctx);
    assert_eq!(
        unsafe { (*ctx).ptregs.pc },
        guest_a_logical + 8 + (prefix_words as u64 * 4)
    );
    if memory {
        if mem_pair_q {
            for index in 0..32usize {
                assert_eq!(unsafe { (*ctx).fpstate[8 + index] }, (index + 1) as u8);
            }
        } else {
            assert_eq!(
                unsafe {
                    (*ctx).ptregs.regs[if mem_dest_x16 || mem_store_x16 {
                        16
                    } else {
                        12
                    }]
                },
                expected_value
            );
        }
        if mem_base_x16 {
            assert_eq!(unsafe { (*ctx).ptregs.regs[16] }, data_logical);
        }
        if mem_unscaled || mem_preindex || mem_postindex {
            let expected = if mem_unscaled || mem_postindex {
                data_logical + 8
            } else {
                data_logical
            };
            assert_eq!(unsafe { (*ctx).ptregs.regs[13] }, expected);
        }
        if mem_adr {
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, guest_a_logical + 4);
        }
        if store {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE);
        }
        if mem_atomic {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE + 1);
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, 0);
        }
        if mem_swp {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE2);
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, DATA_VALUE);
        }
        if pair {
            if !mem_pair_q {
                assert_eq!(unsafe { (*ctx).ptregs.regs[13] }, DATA_VALUE2);
            }
            assert_eq!(
                unsafe { (*ctx).ptregs.regs[14] },
                data_logical
                    + if mem_pair_pre || mem_pair_post || mem_pair_store {
                        16
                    } else {
                        0
                    }
            );
            if mem_pair_store {
                let host = guest_memory::host_address(data_logical + 16, 16).unwrap();
                assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE);
                assert_eq!(unsafe { ((host + 8) as *const u64).read() }, DATA_VALUE2);
            }
            if mem_pair_sp {
                assert_eq!(unsafe { (*ctx).ptregs.sp }, data_logical);
            }
        }
    }
    assert_eq!(unsafe { (*ctx).tls }, 0xbeef);
    unsafe { (*ctx).ptregs.regs[0] = 101 };

    enqueue(queue, ctx, id, 1 + sequence_shift);
    if branch_code_fault {
        wait_state(ctx, abi::context_state_CONTEXT_STATE_FAULT);
        unsafe {
            assert_eq!((*ctx).ptregs.pc, guest_b_logical);
            assert_eq!((*ctx).ptregs.sp, stack_top);
            for index in 0..31usize {
                let expected = if index == 0 {
                    101
                } else if index == 8 {
                    172
                } else if index == 11 {
                    guest_b_logical
                } else if index == 18 {
                    0x118
                } else {
                    0x100 + index as u64
                };
                assert_eq!((*ctx).ptregs.regs[index], expected, "取指故障现场 x{index}");
            }
            assert_eq!((*ctx).ptregs.pstate & 0xf000_0000, 0x4000_0000);
            assert_eq!(&(&(*ctx).fpstate)[..expected_fp.len()], &expected_fp);
            assert_eq!((*ctx).tls, 0xbeef);
            let common = &(*ctx).siginfo.__bindgen_anon_1.__bindgen_anon_1;
            assert_eq!(common._sifields._sigfault._addr as u64, guest_b_logical);
            assert_eq!((*ctx).err & (0x3f << 26), 0x20 << 26);
        }
        map_guest_code(0x20000, guest_b as *const u32, guest_b_words);
        unsafe {
            (*ctx).signo = 0;
            (*ctx).siginfo = core::mem::zeroed();
            (*ctx).err = 0;
        }
        enqueue(queue, ctx, id, 2 + sequence_shift);
        wait_trap(ctx);
        assert_eq!(unsafe { (*ctx).ptregs.pc }, guest_b_logical + 12);
        assert_eq!(unsafe { (*ctx).ptregs.regs[9] }, 0xbeef);
        println!("systrap queue: branch code fault, page repair and retry passed");
        std::process::exit(0);
    }
    wait_trap(ctx);
    assert_eq!(
        unsafe { (*ctx).ptregs.pc },
        guest_a_logical + 20 + (prefix_words as u64 * 4)
    );
    assert_eq!(unsafe { (*ctx).ptregs.regs[0] }, 101);
    unsafe {
        (*ctx).ptregs.regs[0] = 202;
        (*ctx).ptregs.regs[19] = 0x313;
        (*ctx).ptregs.pc = guest_b_logical;
        (*ctx).tls = 0xcafe;
    }

    enqueue(queue, ctx, id, 2 + sequence_shift);
    wait_trap(ctx);
    assert_eq!(unsafe { (*ctx).ptregs.pc }, guest_b_logical + 12);
    assert_eq!(unsafe { (*ctx).ptregs.regs[0] }, 202);
    assert_eq!(unsafe { (*ctx).ptregs.regs[9] }, 0xcafe);
    assert_eq!(unsafe { (*ctx).ptregs.regs[18] }, 0x118);
    assert_eq!(unsafe { (*ctx).ptregs.regs[19] }, 0x313);
    assert_eq!(
        unsafe { (*ctx).fpstate[8] },
        if mem_pair_q { 1 } else { 0x44 }
    );
    assert_eq!(unsafe { (*ctx).fpstate[8 + 31 * 16] }, 0x55);
    unsafe {
        (*ctx).ptregs.regs[0] = 303;
        (*ctx).ptregs.regs[19] = 0x414;
        (*ctx).ptregs.pc = guest_a_logical;
        (*ctx).tls = 0xdead;
        if pair {
            (*ctx).ptregs.regs[14] = data_logical;
            if mem_pair_sp {
                (*ctx).ptregs.sp = 0x41000;
            }
        }
        if mem_unscaled || mem_preindex || mem_postindex {
            (*ctx).ptregs.regs[13] = if mem_unscaled {
                data_logical + 8
            } else if mem_preindex {
                data_logical - 8
            } else {
                data_logical
            };
        }
    }
    enqueue(queue, ctx, id, 3 + sequence_shift);
    wait_trap(ctx);
    assert_eq!(
        unsafe { (*ctx).ptregs.pc },
        guest_a_logical + 8 + (prefix_words as u64 * 4)
    );
    if memory {
        if mem_pair_q {
            for index in 0..32usize {
                assert_eq!(unsafe { (*ctx).fpstate[8 + index] }, (index + 1) as u8);
            }
        } else {
            assert_eq!(
                unsafe {
                    (*ctx).ptregs.regs[if mem_dest_x16 || mem_store_x16 {
                        16
                    } else {
                        12
                    }]
                },
                if mem_atomic {
                    DATA_VALUE + 2
                } else {
                    expected_value
                }
            );
        }
        if mem_base_x16 {
            assert_eq!(unsafe { (*ctx).ptregs.regs[16] }, data_logical);
        }
        if mem_unscaled || mem_preindex || mem_postindex {
            let expected = if mem_unscaled || mem_postindex {
                data_logical + 8
            } else {
                data_logical
            };
            assert_eq!(unsafe { (*ctx).ptregs.regs[13] }, expected);
        }
        if mem_adr {
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, guest_a_logical + 4);
        }
        if store {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE);
        }
        if mem_atomic {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE + 2);
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, 0);
        }
        if mem_swp {
            let host = guest_memory::host_address(data_logical, 8).unwrap();
            assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE2);
            assert_eq!(unsafe { (*ctx).ptregs.regs[14] }, DATA_VALUE2);
        }
        if pair {
            if !mem_pair_q {
                assert_eq!(unsafe { (*ctx).ptregs.regs[13] }, DATA_VALUE2);
            }
            assert_eq!(
                unsafe { (*ctx).ptregs.regs[14] },
                data_logical
                    + if mem_pair_pre || mem_pair_post || mem_pair_store {
                        16
                    } else {
                        0
                    }
            );
            if mem_pair_store {
                let host = guest_memory::host_address(data_logical + 16, 16).unwrap();
                assert_eq!(unsafe { (host as *const u64).read() }, DATA_VALUE);
                assert_eq!(unsafe { ((host + 8) as *const u64).read() }, DATA_VALUE2);
            }
            if mem_pair_sp {
                assert_eq!(unsafe { (*ctx).ptregs.sp }, data_logical);
            }
        }
    }
    assert_eq!(unsafe { (*ctx).ptregs.regs[0] }, 303);
    assert_eq!(unsafe { (*ctx).ptregs.regs[19] }, 0x414);
    assert_eq!(unsafe { (*ctx).tls }, 0xdead);
    println!(
        "systrap queue: direct syscall, mapped branch, context switch, TLS and FPSIMD passed (fds={by_fd}, mapped={mapped}, memory={memory})"
    );
    std::process::exit(0);
}

#[cfg(feature = "direct-probes")]
fn main() {
    run();
}
