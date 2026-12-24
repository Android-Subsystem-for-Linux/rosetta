//! 运行时设备测试共用的窗口、编译、LSE 故障捕获、管道与逐字 BRK 脚手架。

use super::*;
use crate::{
    backend::Artifact,
    recovery::{Layout, Location, Pc},
    runtime::memory::Reservation,
    target::{A64Features, Target},
};
use std::{
    ffi::CStr,
    fs::OpenOptions,
    mem::size_of_val,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
};

pub(super) fn page_size() -> usize {
    rustix::param::page_size()
}

pub(super) fn require_lse(suite: &str) {
    // SAFETY: `getauxval` reads the kernel-published auxiliary vector for the current process.
    let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) };
    assert_ne!(
        hwcap & libc::HWCAP_ATOMICS,
        0,
        "{suite} requires real HWCAP_ATOMICS"
    );
}

pub(super) fn lse_target() -> Target {
    let features = A64Features::new(false, true);
    Target::new(features, features).unwrap()
}

pub(super) fn a64_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

pub(super) fn compile_a64_words(pc: u64, words: &[u32], target: Target) -> Artifact {
    Compiler::compile(Source::new(Isa::A64, pc, a64_bytes(words)).unwrap(), target).unwrap()
}

pub(super) fn publish_captured(arena: &mut Arena, artifact: &Artifact) -> Arc<Executable> {
    capture(artifact);
    arena.publish(artifact).unwrap()
}

pub(super) fn rw_reservation(size: usize) -> Reservation {
    let mut memory = Reservation::new(size).unwrap();
    memory
        .protect(0, size, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    memory
}

pub(super) fn reset_reservation_page(
    memory: &Reservation,
    page_offset: usize,
    offset: u64,
    value: u64,
) {
    let len = memory.page_size();
    assert!(page_offset + len <= memory.capacity());
    // SAFETY: Caller owns the writable reservation page and no guest execution is active.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut((memory.base() + page_offset as u64) as *mut u8, len)
    };
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = (index.wrapping_mul(73) ^ (index >> 3)) as u8;
    }
    bytes[offset as usize..offset as usize + 8].copy_from_slice(&value.to_le_bytes());
}

pub(super) fn reservation_page(memory: &Reservation, page_offset: usize) -> &[u8] {
    let len = memory.page_size();
    assert!(page_offset + len <= memory.capacity());
    // SAFETY: Caller owns the readable reservation page and no guest execution is active.
    unsafe { std::slice::from_raw_parts((memory.base() + page_offset as u64) as *const u8, len) }
}

pub(super) fn pressure_words(word: u32) -> Vec<u32> {
    let mut words = vec![0xc85f_7c7f, 0xd503_3f5f]; // LDXR XZR,[X3]; CLREX.
    // Every ordinary GPR is genuinely used, forcing protected slots into Q lanes.
    words.extend((0..31u32).map(|index| 0x9100_0000 | (index << 5) | index));
    words.push(word);
    words
}

pub(super) fn assert_has_vector_lane_spill(layouts: &[Layout]) {
    assert!(layouts.iter().any(|layout| {
        layout.saved_vectors != 0
            && layout
                .bindings
                .iter()
                .any(|binding| matches!(binding.location, Location::VectorLane { .. }))
    }));
}

pub(super) fn native_pc(code: &Executable, offset: usize) -> u64 {
    code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64
}

pub(super) fn memory_commit_end(artifact: &Artifact, pc: u64) -> usize {
    artifact
        .state_points()
        .iter()
        .find(|point| point.memory && point.pc == Pc::Guest(pc))
        .unwrap()
        .end as usize
}

pub(super) fn guest_pc_at(artifact: &Artifact, offset: usize) -> u64 {
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.start as usize <= offset && offset < point.end as usize)
        .unwrap();
    let Pc::Guest(pc) = point.pc else {
        panic!("expected guest PC at offset={offset}, got {:?}", point.pc);
    };
    pc
}

pub(super) fn classify_brk(stop: Stop, expected_exit: ExitKind, context: &str) -> Option<Fault> {
    match stop {
        Stop::Fault(fault) => {
            assert_eq!(fault.signal(), libc::SIGTRAP, "{context}");
            Some(fault)
        }
        Stop::Boundary(kind) if kind == expected_exit => None,
        other => panic!("{context}: {other:?}"),
    }
}

pub(super) fn pipe2(flags: i32) -> (OwnedFd, OwnedFd) {
    let mut descriptors = [-1; 2];
    // SAFETY: `descriptors` is a valid 2-element output array for `pipe2`.
    assert_eq!(unsafe { libc::pipe2(descriptors.as_mut_ptr(), flags) }, 0);
    // SAFETY: `pipe2` succeeded and returned two freshly opened owned file descriptors.
    unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    }
}

pub(super) fn packet_pipe(packet: bool) -> (OwnedFd, OwnedFd, usize) {
    let flags = libc::O_CLOEXEC | libc::O_NONBLOCK | if packet { libc::O_DIRECT } else { 0 };
    let (reader, writer) = pipe2(flags);
    // 四个短 packet 各占一个 page；16K 页设备也必须容纳四个 packet。
    let requested = (page_size() as i32 * 4).max(16384);
    // SAFETY: `reader` is a live owned pipe fd; `F_SETPIPE_SZ` takes a single `c_int` argument.
    let capacity = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETPIPE_SZ, requested) };
    assert!(capacity >= requested, "{:?}", io::Error::last_os_error());
    // SAFETY: `reader` is a live owned pipe fd.
    assert_eq!(
        unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETPIPE_SZ) },
        capacity
    );
    (reader, writer, capacity as usize)
}

pub(super) fn pipe_unread(fd: i32) -> usize {
    let mut bytes = -1i32;
    // SAFETY: `FIONREAD` writes a single `c_int` to `&mut bytes`.
    assert_eq!(unsafe { libc::ioctl(fd, libc::FIONREAD, &mut bytes) }, 0);
    assert!(bytes >= 0);
    bytes as usize
}

pub(super) fn errno_ptr() -> *mut i32 {
    #[cfg(target_os = "android")]
    // SAFETY: `__errno` returns the calling thread's errno slot.
    unsafe {
        libc::__errno()
    }
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns the calling thread's errno slot.
    unsafe {
        libc::__errno_location()
    }
}

/// 双页故障窗口：首页为数据，次页在 `arm()` 时按 `kind` 施加 unmap/RO/EOF/unaligned 故障。
pub(super) struct FaultWindow {
    pointer: *mut libc::c_void,
    page: usize,
    owned_len: usize,
    kind: u32,
    backing: Option<OwnedFd>,
}

impl FaultWindow {
    pub const VALUE: u64 = 0x8787_8787_8787_8787;

    pub fn new(kind: u32, eof_name: &CStr) -> Self {
        let page = page_size();
        let backing = (kind == 2).then(|| {
            let fd = rustix::fs::memfd_create(eof_name, rustix::fs::MemfdFlags::CLOEXEC).unwrap();
            rustix::fs::ftruncate(&fd, (page * 2) as u64).unwrap();
            fd
        });
        // SAFETY: `mmap` creates an independent 2-page RW mapping backed by `backing` or anon memory.
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page * 2,
                libc::PROT_READ | libc::PROT_WRITE,
                if backing.is_some() {
                    libc::MAP_SHARED
                } else {
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS
                },
                backing.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                0,
            )
        };
        assert_ne!(pointer, libc::MAP_FAILED);
        // SAFETY: `pointer` is freshly mapped RW for `page * 2` bytes.
        unsafe { std::ptr::write_bytes(pointer.cast::<u8>(), 0x87, page * 2) };
        Self {
            pointer,
            page,
            owned_len: page * 2,
            kind,
            backing,
        }
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn base(&self) -> u64 {
        self.pointer as u64
    }

    pub fn offset(&self) -> u64 {
        self.page as u64 + u64::from(self.kind == 3)
    }

    pub fn prefix(&self) -> &[u8] {
        // SAFETY: First page remains mapped and readable throughout `FaultWindow`'s lifetime.
        unsafe { std::slice::from_raw_parts(self.pointer.cast(), self.page) }
    }

    pub fn arm(&mut self) {
        // SAFETY: `pointer` spans at least two pages until `arm` unmaps the second page.
        let second = unsafe { self.pointer.cast::<u8>().add(self.page).cast() };
        match self.kind {
            0 => {
                // SAFETY: Unmaps the owned second page and updates `owned_len` accordingly.
                assert_eq!(unsafe { libc::munmap(second, self.page) }, 0);
                self.owned_len = self.page;
            }
            1 => {
                // SAFETY: Tightens the owned second page to read-only.
                assert_eq!(
                    unsafe { libc::mprotect(second, self.page, libc::PROT_READ) },
                    0
                );
            }
            2 => {
                rustix::fs::ftruncate(self.backing.as_ref().unwrap(), self.page as u64).unwrap();
            }
            3 => {}
            other => unreachable!("unsupported fault kind {other}"),
        }
    }
}

impl Drop for FaultWindow {
    fn drop(&mut self) {
        // SAFETY: Unmaps the remaining `owned_len` bytes created by `Self::new`.
        assert_eq!(unsafe { libc::munmap(self.pointer, self.owned_len) }, 0);
    }
}

static FAULT_OUTPUT: AtomicI32 = AtomicI32::new(-1);
static FAULT_BASE: AtomicU64 = AtomicU64::new(0);
static FAULT_WORD_MASK: AtomicU32 = AtomicU32::new(0);
static FAULT_WORD_EXPECTED: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn capture_native_fault(
    signal: i32,
    info: *mut libc::siginfo_t,
    raw: *mut libc::c_void,
) {
    // SAFETY: Kernel delivers valid `ucontext_t` and `siginfo_t` pointers to `SA_SIGINFO` handlers.
    let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
    let Ok(state) = crate::runtime::context::SignalContext::new(context).capture() else {
        // SAFETY: Async-signal-safe termination on capture failure.
        unsafe { libc::_exit(90) }
    };
    // SAFETY: `state.pc` is the faulting executable A64 instruction word.
    let word = unsafe { (state.pc as *const u32).read() };
    // SAFETY: `info` is the non-null `siginfo_t` passed by the kernel.
    let (code, addr) = unsafe { ((*info).si_code, (*info).si_addr() as u64) };
    let packet = [
        signal as u64,
        code as u64,
        addr.wrapping_sub(FAULT_BASE.load(Ordering::Relaxed)),
        state.gpr[0],
        u64::from(word),
        state.syndrome.unwrap_or(0),
        u64::from(state.syndrome.is_some()),
    ];
    let size = size_of_val(&packet);
    // SAFETY: `FAULT_OUTPUT` is an open output fd installed before arming the fault.
    let written = unsafe {
        libc::write(
            FAULT_OUTPUT.load(Ordering::Relaxed),
            packet.as_ptr().cast(),
            size,
        )
    };
    let mask = FAULT_WORD_MASK.load(Ordering::Relaxed);
    let expected = FAULT_WORD_EXPECTED.load(Ordering::Relaxed);
    let status = if written == size as isize && word & mask == expected {
        0
    } else {
        91
    };
    // SAFETY: Async-signal-safe termination after writing the capture packet.
    unsafe { libc::_exit(status) };
}

/// 在独立子进程中捕获原生 LSE 指令的真实同步故障，或在未故障时写出结果包。
pub(super) fn capture_native_fault_child(
    file_env: &str,
    base: u64,
    word_mask: u32,
    word_expected: u32,
    run: impl FnOnce() -> u64,
) {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var(file_env).unwrap())
        .unwrap();
    FAULT_OUTPUT.store(file.as_raw_fd(), Ordering::Relaxed);
    FAULT_BASE.store(base, Ordering::Relaxed);
    FAULT_WORD_MASK.store(word_mask, Ordering::Relaxed);
    FAULT_WORD_EXPECTED.store(word_expected, Ordering::Relaxed);
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL] {
        // SAFETY: Zeroed `sigaction` is populated before installation.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = capture_native_fault as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        // SAFETY: `action` points to our async-signal-safe handler with all signals masked.
        unsafe {
            libc::sigfillset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    let result = run();
    let packet = [0u64, 0, 0, result, 0, 0, 0];
    // SAFETY: `file` is open for writing and `packet` has `size_of_val(&packet)` initialized bytes.
    assert_eq!(
        unsafe {
            libc::write(
                file.as_raw_fd(),
                packet.as_ptr().cast(),
                size_of_val(&packet),
            )
        },
        size_of_val(&packet) as isize
    );
}

/// 运行原生故障捕获子测试并读回 7 个 u64 捕获字段。
pub(super) fn run_native_fault_oracle(
    test_path: &str,
    arg_env: &str,
    arg_value: &str,
    file_env: &str,
    file_name: &str,
    emit_name: Option<&str>,
) -> Vec<u64> {
    let binary = std::env::current_exe().unwrap();
    let path = binary.parent().unwrap().join(file_name);
    let output = std::process::Command::new(binary)
        .args(["--exact", test_path, "--test-threads=1"])
        .env(arg_env, arg_value)
        .env(file_env, &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(bytes.len(), 56);
    if let Some(name) = emit_name {
        with_emit_dir(|directory| {
            std::fs::write(directory.join(name), &bytes).unwrap();
        });
    }
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect()
}
