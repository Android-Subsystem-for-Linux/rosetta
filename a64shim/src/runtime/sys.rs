//! 宿主系统调用、计时与原生映射。客体 syscall 不经过这里。

mod cache;
pub(crate) use cache::CacheStorage;

use crate::abi::HostAddress;
use core::sync::atomic::{AtomicU64, Ordering};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

/// Own the sampler directory for the control connection's lifetime. Sampling
/// does not need another FD, including when the process reaches EMFILE.
pub struct DescriptorSampler {
    directory: OwnedFd,
    buffer: [core::mem::MaybeUninit<u8>; 8192],
}

impl DescriptorSampler {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            directory: rustix::fs::openat(
                rustix::fs::CWD,
                c"/proc/self/fd",
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )?,
            buffer: [core::mem::MaybeUninit::uninit(); 8192],
        })
    }

    /// Includes this long-lived sampler FD. The walk is advisory because other
    /// threads can open or close descriptors while getdents is running.
    pub fn sample(&mut self) -> io::Result<(u32, u32)> {
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .unwrap_or(i32::MAX as u64)
            .min(i32::MAX as u64);
        rustix::fs::seek(&self.directory, rustix::fs::SeekFrom::Start(0))?;
        let mut directory = rustix::fs::RawDir::new(&self.directory, &mut self.buffer);
        let mut count = 0;
        while let Some(entry) = directory.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            };
            if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
                count += 1;
            }
        }
        Ok((limit as u32, count))
    }
}

#[cfg(feature = "probe")]
static RECEIVE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "probe")]
pub fn probe_receive_interrupts() -> u64 {
    RECEIVE_INTERRUPTS.load(Ordering::Relaxed)
}

/// 附加过滤只属于 DBT 执行线程,不装到 ART 或辅助线程。
pub struct ExecutionFilter;

impl ExecutionFilter {
    // 性能测量可以改变这项策略;安装失败不能改变它。
    const ENABLED: bool = true;

    #[cfg(feature = "probe")]
    fn probe_policy() -> &'static core::sync::atomic::AtomicBool {
        static ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
        &ENABLED
    }

    #[cfg(feature = "probe")]
    pub fn probe_set_enabled(enabled: bool) {
        Self::probe_policy().store(enabled, Ordering::Relaxed);
    }

    #[cfg(feature = "probe")]
    pub fn probe_measure_syscalls() -> io::Result<()> {
        std::thread::spawn(|| {
            let enabled = Self::probe_policy().load(Ordering::Relaxed);
            let start = std::time::Instant::now();
            Self::install()?;
            log::info!(
                "SECCOMP_INSTALL enabled={enabled} nanoseconds={}",
                start.elapsed().as_nanos()
            );
            let word = core::sync::atomic::AtomicI32::new(0);
            let iterations = 100_000;
            for sample in 0..16 {
                let start = std::time::Instant::now();
                for _ in 0..iterations {
                    unsafe {
                        libc::syscall(
                            libc::SYS_futex,
                            word.as_ptr(),
                            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
                            1,
                        );
                    }
                }
                let futex_ns = start.elapsed().as_nanos();
                let start = std::time::Instant::now();
                for _ in 0..iterations {
                    unsafe { libc::syscall(libc::SYS_getpid) };
                }
                let getpid_ns = start.elapsed().as_nanos();
                log::info!(
                    "SECCOMP_PERF {{\"enabled\":{enabled},\"sample\":{sample},\"iterations\":{iterations},\"futex_ns\":{futex_ns},\"getpid_ns\":{getpid_ns}}}"
                );
            }
            Ok(())
        })
        .join()
        .map_err(|_| io::Error::other("seccomp benchmark thread panicked"))?
    }

    pub fn install() -> io::Result<()> {
        #[cfg(feature = "probe")]
        if !Self::probe_policy().load(Ordering::Relaxed) {
            return Ok(());
        }
        if !Self::ENABLED {
            return Ok(());
        }
        let mut instructions = Self::program(pid() as u32);
        let program = libc::sock_fprog {
            len: instructions.len() as u16,
            filter: instructions.as_mut_ptr(),
        };
        if unsafe {
            libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                1 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // 不让 seccomp 顺带开启额外的推测执行缓解。旧内核拒绝 SPEC_ALLOW 时,
        // prctl 路径仍安装同一份过滤。
        let installed = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                linux_raw_sys::ptrace::SECCOMP_SET_MODE_FILTER,
                linux_raw_sys::ptrace::SECCOMP_FILTER_FLAG_SPEC_ALLOW,
                &program as *const libc::sock_fprog,
            )
        };
        if installed == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
            return Err(error);
        }
        if unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &program as *const libc::sock_fprog,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn program(process: u32) -> Vec<libc::sock_filter> {
        use linux_raw_sys::ptrace::{
            AUDIT_ARCH_AARCH64, BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W,
        };
        let load = BPF_LD | BPF_W | BPF_ABS;
        let equal = BPF_JMP | BPF_JEQ | BPF_K;
        let ret = BPF_RET | BPF_K;
        let allow = libc::SECCOMP_RET_ALLOW;
        let deny = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
        let arch = core::mem::offset_of!(libc::seccomp_data, arch) as u32;
        let number = core::mem::offset_of!(libc::seccomp_data, nr) as u32;
        let first_argument = core::mem::offset_of!(libc::seccomp_data, args) as u32;
        let mut program = vec![
            Self::instruction(load, 0, 0, arch),
            Self::instruction(equal, 1, 0, AUDIT_ARCH_AARCH64),
            Self::instruction(ret, 0, 0, deny),
            Self::instruction(load, 0, 0, number),
            Self::instruction(equal, 0, 1, libc::SYS_futex as u32),
            Self::instruction(ret, 0, 0, allow),
        ];
        for syscall in [
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_clone,
            libc::SYS_clone3,
            libc::SYS_ptrace,
            libc::SYS_process_vm_writev,
            libc::SYS_kill,
            libc::SYS_tkill,
        ] {
            program.extend([
                Self::instruction(equal, 0, 1, syscall as u32),
                Self::instruction(ret, 0, 0, deny),
            ]);
        }
        for syscall in [libc::SYS_process_vm_readv, libc::SYS_tgkill] {
            program.extend([
                Self::instruction(equal, 0, 4, syscall as u32),
                Self::instruction(load, 0, 0, first_argument),
                Self::instruction(equal, 0, 1, process),
                Self::instruction(ret, 0, 0, allow),
                Self::instruction(ret, 0, 0, deny),
            ]);
        }
        program.push(Self::instruction(ret, 0, 0, allow));
        program
    }

    fn instruction(code: u32, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        }
    }
}

pub fn hardware_capabilities() -> u64 {
    unsafe { libc::getauxval(libc::AT_HWCAP) as u64 }
}

#[cfg(feature = "probe")]
fn call_go_probe(symbol: &core::ffi::CStr) -> io::Result<()> {
    let library =
        unsafe { libc::dlopen(c"libgoprobe.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if library.is_null() {
        return Err(io::Error::other("未找到 Go 信号探针库"));
    }
    // Go 的线程与信号处置覆盖进程寿命,此库不做 dlclose。
    let address = unsafe { libc::dlsym(library, symbol.as_ptr()) };
    if address.is_null() {
        return Err(io::Error::other("缺少 Go 信号探针入口"));
    }
    let function: crate::cbinding::bionic::a64_probe_go_fn =
        unsafe { core::mem::transmute(address) };
    let result = unsafe { function.expect("已解析探针入口")() };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("Go 信号探针失败: {result}")))
    }
}

#[cfg(feature = "probe")]
pub fn probe_start_go() -> io::Result<()> {
    call_go_probe(c"DbtGoProbeStart")
}

#[cfg(feature = "probe")]
pub fn probe_stop_go() -> io::Result<()> {
    call_go_probe(c"DbtGoProbeStop")
}

/// 注册进程级取指同步。命令值由 Linux membarrier ABI 定义;
/// 旧内核或未提供该命令的宿主改走控制信号同步。
pub fn register_code_sync() -> bool {
    // Android 8/9 的应用调用策略尚未放行 membarrier,不能以一次
    // 会触发宿主 SIGSYS 的查询探测能力。旧版本直接使用信号确认。
    // NDK 在 API 29 前将 device-api getter 定义为 C inline,直接使用
    // 它所依据的公开属性接口。libc 已提供声明,不额外生成绑定。
    let mut version = [0u8; libc::PROP_VALUE_MAX as usize];
    let length = unsafe {
        libc::__system_property_get(
            c"ro.build.version.sdk".as_ptr(),
            version.as_mut_ptr().cast(),
        )
    };
    let api = usize::try_from(length)
        .ok()
        .and_then(|length| version.get(..length))
        .and_then(|bytes| core::str::from_utf8(bytes).ok())
        .and_then(|text| text.parse::<u32>().ok());
    if api.is_none_or(|api| api < 29) {
        return false;
    }
    const SYNC_CORE: u64 = 1 << 5;
    const REGISTER_SYNC_CORE: u64 = 1 << 6;
    let commands = syscall(libc::SYS_membarrier as u64, [0; 6]);
    commands >= 0
        && commands as u64 & (SYNC_CORE | REGISTER_SYNC_CORE) == (SYNC_CORE | REGISTER_SYNC_CORE)
        && syscall(
            libc::SYS_membarrier as u64,
            [REGISTER_SYNC_CORE, 0, 0, 0, 0, 0],
        ) == 0
}

pub fn synchronize_code_cores() -> io::Result<()> {
    let result = syscall(libc::SYS_membarrier as u64, [1 << 5, 0, 0, 0, 0, 0]);
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(-result as i32))
    }
}

/// A pipe receiver bound by its own native thread. Linux retains the original
/// struct pid, so a later process/thread with the same number cannot receive it.
pub struct SignalPipe {
    fd: OwnedFd,
    buffer: core::cell::UnsafeCell<Box<[u8]>>,
    _thread: core::marker::PhantomData<std::rc::Rc<()>>,
}
impl SignalPipe {
    pub fn bind(fd: OwnedFd) -> io::Result<Self> {
        Self::bind_signal(fd, libc::SIGCHLD)
    }

    /// Bind the process identity, independent of any native thread's retirement.
    /// The Engine retains this receiver even after stop has joined its threads.
    pub fn bind_kill(fd: OwnedFd) -> io::Result<OwnedFd> {
        Self::bind_signal(fd, libc::SIGKILL).map(|pipe| pipe.fd)
    }

    fn bind_signal(fd: OwnedFd, signo: i32) -> io::Result<Self> {
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        let mut stat: libc::stat = unsafe { core::mem::zeroed() };
        if flags < 0 || unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if flags & libc::O_ACCMODE != libc::O_RDONLY
            || flags & libc::O_NONBLOCK == 0
            || stat.st_mode & libc::S_IFMT != libc::S_IFIFO
            || !matches!(signo, libc::SIGCHLD | libc::SIGKILL)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let capacity = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPIPE_SZ) };
        if capacity <= 0 {
            return Err(io::Error::last_os_error());
        }
        // No resizing after handoff. A single read covering the entire capacity
        // empties the pipe under the kernel lock, bounding work in the handler.
        let buffer = vec![
            0;
            if signo == libc::SIGCHLD {
                capacity as usize
            } else {
                0
            }
        ]
        .into_boxed_slice();
        let owner = ndk_sys::f_owner_ex {
            type_: if signo == libc::SIGKILL {
                ndk_sys::F_OWNER_PID
            } else {
                ndk_sys::F_OWNER_TID
            } as i32,
            pid: if signo == libc::SIGKILL {
                pid()
            } else {
                native_tid()
            },
        };
        if unsafe { libc::fcntl(fd.as_raw_fd(), ndk_sys::F_SETOWN_EX as i32, &owner) } != 0
            || unsafe { libc::fcntl(fd.as_raw_fd(), ndk_sys::F_SETSIG as i32, signo) } != 0
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_ASYNC) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            buffer: core::cell::UnsafeCell::new(buffer),
            _thread: core::marker::PhantomData,
        })
    }

    /// Only the owning thread's SIGCHLD handler may touch the buffer. SIGCHLD
    /// is masked during that handler; setup/destruction never access it concurrently.
    pub(super) unsafe fn drain(&self) {
        let buffer = unsafe { &mut *self.buffer.get() };
        loop {
            let result = syscall(
                libc::SYS_read as u64,
                [
                    self.fd.as_raw_fd() as u64,
                    buffer.as_mut_ptr() as u64,
                    buffer.len() as u64,
                    0,
                    0,
                    0,
                ],
            );
            match result {
                value if value >= 0 => return,
                value if value == -i64::from(libc::EAGAIN) => return,
                value if value == -i64::from(libc::EINTR) => continue,
                _ => {
                    syscall(libc::SYS_exit_group as u64, [125, 0, 0, 0, 0, 0]);
                    return;
                }
            }
        }
    }

    #[cfg(any(feature = "probe", test))]
    pub fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }
}

/// UniFFI 的 FD 移交在此收口。调用方约定每个有效 FD 只移交一次。
pub fn take_fds(fds: Vec<i32>) -> Result<Vec<OwnedFd>, io::Error> {
    let mut owned = Vec::new();
    let mut invalid = false;
    for fd in fds {
        if fd < 0
            || owned
                .iter()
                .any(|already: &OwnedFd| already.as_raw_fd() == fd)
        {
            invalid = true;
            continue;
        }
        owned.push(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    if invalid {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    Ok(owned)
}

pub fn peer_created_by(fd: &OwnedFd, trusted_uid: u32) -> bool {
    rustix::net::sockopt::socket_peercred(fd)
        .is_ok_and(|credentials| credentials.uid.as_raw() == trusted_uid)
}

/// 对仅有 guest EXEC 权限的来源进行位置读取，不依赖共享 seek offset。
pub fn file_bytes(fd: &OwnedFd, offset: u64, bytes: &mut [u8]) -> io::Result<usize> {
    loop {
        let result = unsafe {
            ndk_sys::pread(
                fd.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                offset as _,
            )
        };
        if result >= 0 {
            return Ok(result as usize);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// 只读取本进程投影,不附着其他进程。内核 copy_from_user 的短读/EFAULT
/// 不会让执行端因不可读页或已截断的 backing 收到 SIGSEGV/SIGBUS。
pub fn native_bytes(address: HostAddress, bytes: &mut [u8]) -> io::Result<usize> {
    if unsafe { source_copy(bytes.as_mut_ptr(), address.0 as *const u8, bytes.len()) } != 0 {
        return Ok(bytes.len());
    }
    let local = ndk_sys::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len() as _,
    };
    let remote = ndk_sys::iovec {
        iov_base: address.0 as *mut _,
        iov_len: bytes.len() as _,
    };
    loop {
        let result = unsafe {
            crate::cbinding::bionic::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0)
        };
        if result >= 0 {
            return Ok(result as usize);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}
/// 叶复制函数不改变栈和 callee-save。仅三个源 load 的同步故障可由
/// signal 重定位到失败返回;不使用 longjmp 跨越 Rust 析构/锁帧。
#[unsafe(naked)]
unsafe extern "C" fn source_copy(_dst: *mut u8, _src: *const u8, _bytes: usize) -> u32 {
    core::arch::naked_asm!(
        "hint #34",
        "cmp x2, #128",
        "b.lo 5f",
        ".global a64_source_load128a",
        ".hidden a64_source_load128a",
        "a64_source_load128a:",
        "ldp q0, q1, [x1]",
        ".global a64_source_load128b",
        ".hidden a64_source_load128b",
        "a64_source_load128b:",
        "ldp q2, q3, [x1, #32]",
        ".global a64_source_load128c",
        ".hidden a64_source_load128c",
        "a64_source_load128c:",
        "ldp q4, q5, [x1, #64]",
        ".global a64_source_load128d",
        ".hidden a64_source_load128d",
        "a64_source_load128d:",
        "ldp q6, q7, [x1, #96]",
        "stp q0, q1, [x0]",
        "stp q2, q3, [x0, #32]",
        "stp q4, q5, [x0, #64]",
        "stp q6, q7, [x0, #96]",
        "add x0, x0, #128",
        "add x1, x1, #128",
        "sub x2, x2, #128",
        "cmp x2, #128",
        "b.hs a64_source_load128a",
        "5:",
        "cmp x2, #16",
        "b.lo 2f",
        ".global a64_source_load16",
        ".hidden a64_source_load16",
        "a64_source_load16:",
        "ldr q0, [x1], #16",
        "str q0, [x0], #16",
        "sub x2, x2, #16",
        "cmp x2, #16",
        "b.hs a64_source_load16",
        "2:",
        "cmp x2, #4",
        "b.lo 3f",
        ".global a64_source_load4",
        ".hidden a64_source_load4",
        "a64_source_load4:",
        "ldr w3, [x1], #4",
        "str w3, [x0], #4",
        "sub x2, x2, #4",
        "cmp x2, #4",
        "b.hs a64_source_load4",
        "3:",
        "cbz x2, 4f",
        ".global a64_source_load1",
        ".hidden a64_source_load1",
        "a64_source_load1:",
        "ldrb w3, [x1], #1",
        "strb w3, [x0], #1",
        "sub x2, x2, #1",
        "cbnz x2, a64_source_load1",
        "4:",
        "mov w0, #1",
        "ret",
        ".global a64_source_failure",
        ".hidden a64_source_failure",
        "a64_source_failure:",
        "mov w0, #0",
        "ret",
    );
}
/// 为已识别的受保护源码读取返回汇编续点。
///
/// # Safety
/// 只有对应的源码读取故障才能在非零结果处恢复,且寄存器状态须按该读取
/// 的汇编 ABI 保持。
#[unsafe(naked)]
pub unsafe extern "C" fn source_read_fixup(_pc: u64) -> u64 {
    core::arch::naked_asm!(
        "hint #34",
        "adrp x9, a64_source_load128a",
        "add x9, x9, :lo12:a64_source_load128a",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load128b",
        "add x9, x9, :lo12:a64_source_load128b",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load128c",
        "add x9, x9, :lo12:a64_source_load128c",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load128d",
        "add x9, x9, :lo12:a64_source_load128d",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load16",
        "add x9, x9, :lo12:a64_source_load16",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load4",
        "add x9, x9, :lo12:a64_source_load4",
        "cmp x0, x9",
        "b.eq 2f",
        "adrp x9, a64_source_load1",
        "add x9, x9, :lo12:a64_source_load1",
        "cmp x0, x9",
        "b.eq 2f",
        "mov x0, #0",
        "ret",
        "2:",
        "adrp x0, a64_source_failure",
        "add x0, x0, :lo12:a64_source_failure",
        "ret",
    );
}

pub fn map_at(
    address: HostAddress,
    length: u64,
    protection: u64,
    flags: u64,
    fd: Option<&OwnedFd>,
    offset: u64,
) -> i64 {
    syscall(
        libc::SYS_mmap as u64,
        [
            address.0,
            length,
            protection,
            flags,
            fd.map_or(u64::MAX, |fd| fd.as_raw_fd() as u64),
            offset,
        ],
    )
}
pub fn protect(address: HostAddress, length: u64, protection: u64) -> i64 {
    syscall(
        libc::SYS_mprotect as u64,
        [address.0, length, protection, 0, 0, 0],
    )
}
pub fn pid() -> i32 {
    syscall(libc::SYS_getpid as u64, [0; 6]) as i32
}
/// 中止预连接 D-Bus 的读写，唤醒连接线程。
pub fn shutdown(fd: &OwnedFd) {
    syscall(
        libc::SYS_shutdown as u64,
        [fd.as_raw_fd() as u64, libc::SHUT_RDWR as u64, 0, 0, 0, 0],
    );
}
/// 原生执行线程异常不能留下仍存活的死亡哨兵。
pub fn fatal(reason: impl core::fmt::Display) -> ! {
    log::error!("DBT 执行端不可恢复: {reason}");
    syscall(libc::SYS_exit_group as u64, [125, 0, 0, 0, 0, 0]);
    std::process::abort()
}
pub fn file_identity(fd: &OwnedFd) -> io::Result<(u64, u64)> {
    let mut stat: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

static WINDOW_BASE: AtomicU64 = AtomicU64::new(0);
static WINDOW_CAPACITY: AtomicU64 = AtomicU64::new(0);
const CAPACITIES: [u64; 7] = [
    16 << 40,
    8 << 40,
    4 << 40,
    2 << 40,
    1 << 40,
    512 << 30,
    256 << 30,
];

#[derive(Clone, Copy, Debug)]
pub struct GuestWindow {
    pub base: HostAddress,
    pub capacity: u64,
}

impl GuestWindow {
    pub fn native(self, logical: u64) -> HostAddress {
        HostAddress(self.base.0.wrapping_add(logical))
    }
    pub fn logical(self, native: HostAddress) -> u64 {
        native.0.wrapping_sub(self.base.0)
    }
    /// 解除映射只替换底板,不把预留区释放给同一进程的其他分配者。
    pub fn unmap(self, start: u64, length: u64) -> i64 {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            if length == 0 {
                return 0;
            }
            let end = start.saturating_add(length).min(self.capacity);
            if start >= end {
                return 0;
            }
            let address = self.native(start).0;
            let result = syscall(
                libc::SYS_mmap as u64,
                [
                    address,
                    end - start,
                    libc::PROT_NONE as u64,
                    (libc::MAP_PRIVATE
                        | libc::MAP_ANONYMOUS
                        | libc::MAP_FIXED
                        | libc::MAP_NORESERVE) as u64,
                    u64::MAX,
                    0,
                ],
            );
            if result == address as i64 { 0 } else { result }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (start, length);
            -(libc::ENOSYS as i64)
        }
    }
}

// 加载库时先保留连续窗口，避免后加载的 Go/ART 分配将可用空洞
// 切碎。这不安装信号处理器、不创建线程，也不预加载 executor 进程。
#[cfg(target_os = "android")]
extern "C" fn reserve_early_window() {
    let _ = reserve_window();
}
#[cfg(target_os = "android")]
#[used]
#[unsafe(link_section = ".init_array")]
static EARLY_WINDOW: extern "C" fn() = reserve_early_window;

/// 库初始化先预留，attach 串行取得或重试。进程只承载一个地址空间,
/// 保留到进程死亡；客体 munmap 只替换窗口内的底板。
pub fn reserve_window() -> Option<GuestWindow> {
    let existing = WINDOW_CAPACITY.load(Ordering::Acquire);
    if existing != 0 {
        return Some(GuestWindow {
            base: HostAddress(WINDOW_BASE.load(Ordering::Acquire)),
            capacity: existing,
        });
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    for capacity in CAPACITIES {
        let length = capacity + 8192;
        let result = syscall(
            libc::SYS_mmap as u64,
            [
                0,
                length,
                libc::PROT_NONE as u64,
                (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE) as u64,
                u64::MAX,
                0,
            ],
        );
        if result <= 0 {
            continue;
        }
        let base = result as u64 + 4096;
        // 启动调用串行;发布 capacity 前先发布 base,读侧以 capacity 获取。
        WINDOW_BASE.store(base, Ordering::Relaxed);
        WINDOW_CAPACITY.store(capacity, Ordering::Release);
        return Some(GuestWindow {
            base: HostAddress(base),
            capacity,
        });
    }
    None
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "android")
))]
#[inline]
pub fn syscall(number: u64, args: [u64; 6]) -> i64 {
    let mut result = args[0];
    unsafe {
        core::arch::asm!("svc #0",in("x8") number,inlateout("x0") result,in("x1") args[1],in("x2") args[2],in("x3") args[3],in("x4") args[4],in("x5") args[5],options(nostack));
    }
    result as i64
}

#[cfg(not(all(
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "android")
)))]
pub fn syscall(number: u64, args: [u64; 6]) -> i64 {
    // 此路径只用于宿主检查;可执行的 executor 仍要求 Linux A64 ABI。
    let result = unsafe {
        libc::syscall(
            number as libc::c_long,
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
            args[5],
        )
    };
    if result < 0 {
        -(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO) as i64)
    } else {
        result as i64
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub fn ticks() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mrs {value}, cntvct_el0",value=out(reg)value,options(nostack,nomem,preserves_flags));
    }
    value
}

#[cfg(not(target_arch = "aarch64"))]
pub fn ticks() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
}

#[inline]
pub fn futex_wait(address: HostAddress, value: u32) -> i64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        syscall(
            libc::SYS_futex as u64,
            [address.0, libc::FUTEX_WAIT as u64, value as u64, 0, 0, 0],
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (address, value);
        -(libc::ENOSYS as i64)
    }
}

#[inline]
pub fn futex_wake(address: HostAddress, count: u32) -> i64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        syscall(
            libc::SYS_futex as u64,
            [address.0, libc::FUTEX_WAKE as u64, count as u64, 0, 0, 0],
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (address, count);
        -(libc::ENOSYS as i64)
    }
}

pub fn native_tid() -> i32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        syscall(libc::SYS_gettid as u64, [0; 6]) as i32
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_pipe_rejects_socket_and_consumes_descriptor() {
        use std::io::Read;
        let (receiver, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(
            SignalPipe::bind(receiver.into())
                .err()
                .unwrap()
                .raw_os_error(),
            Some(libc::EINVAL)
        );
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn signal_pipe_kills_entire_original_process() {
        use std::{
            io::{BufRead, BufReader},
            os::unix::process::ExitStatusExt,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let (reader, writer) = SignalPipe::pair().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "runtime::sys::tests::signal_pipe_kill_child",
                "--nocapture",
                // Keep the readiness marker on its own line even when CPU
                // affinity makes libtest choose one child test thread.
                "--format=terse",
            ])
            .env("ROSETTA_SIGNAL_KILL_CHILD", "1")
            .stdin(Stdio::from(reader))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "kill receiver failed to bind"
            );
            if line.trim() == "SIGNAL_KILL_READY" {
                break;
            }
        }
        let byte = 1u8;
        assert_eq!(
            syscall(
                libc::SYS_write as u64,
                [
                    writer.as_raw_fd() as u64,
                    &byte as *const u8 as u64,
                    1,
                    0,
                    0,
                    0
                ]
            ),
            1
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.signal(), Some(libc::SIGKILL));
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("kernel did not deliver SIGKILL through the pipe");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    #[ignore = "subprocess receiver for signal_pipe_kills_entire_original_process"]
    fn signal_pipe_kill_child() {
        use std::io::Write;
        if std::env::var("ROSETTA_SIGNAL_KILL_CHILD").as_deref() != Ok("1") {
            return;
        }
        let receiver = take_fds(vec![0]).unwrap().pop().unwrap();
        // The binding thread exits before READY. A thread-owned SIGKILL
        // endpoint would lose its target here; the process-owned endpoint must work.
        let _kill = std::thread::spawn(move || SignalPipe::bind_kill(receiver))
            .join()
            .unwrap()
            .unwrap();
        println!("SIGNAL_KILL_READY");
        std::io::stdout().flush().unwrap();
        let word = core::sync::atomic::AtomicU32::new(0);
        loop {
            syscall(
                libc::SYS_futex as u64,
                [
                    word.as_ptr() as u64,
                    (libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG) as u64,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }
    }

    fn evaluate(number: libc::c_long, process: u32, target: u32, arch: u32) -> u32 {
        use linux_raw_sys::ptrace::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};
        let program = ExecutionFilter::program(process);
        let mut accumulator = 0;
        let mut pc = 0;
        while pc < program.len() {
            let instruction = &program[pc];
            match u32::from(instruction.code) {
                code if code == BPF_LD | BPF_W | BPF_ABS => {
                    accumulator = match instruction.k as usize {
                        offset if offset == core::mem::offset_of!(libc::seccomp_data, arch) => arch,
                        offset if offset == core::mem::offset_of!(libc::seccomp_data, nr) => {
                            number as u32
                        }
                        offset if offset == core::mem::offset_of!(libc::seccomp_data, args) => {
                            target
                        }
                        _ => panic!("unexpected BPF load"),
                    };
                }
                code if code == BPF_JMP | BPF_JEQ | BPF_K => {
                    pc += usize::from(if accumulator == instruction.k {
                        instruction.jt
                    } else {
                        instruction.jf
                    });
                }
                code if code == BPF_RET | BPF_K => return instruction.k,
                _ => panic!("unexpected BPF opcode"),
            }
            pc += 1;
        }
        panic!("filter did not return");
    }

    #[test]
    fn execution_filter_distinguishes_host_operations_and_pid_scope() {
        let arch = linux_raw_sys::ptrace::AUDIT_ARCH_AARCH64;
        let deny = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
        for number in [
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_clone,
            libc::SYS_clone3,
            libc::SYS_ptrace,
            libc::SYS_process_vm_writev,
            libc::SYS_kill,
            libc::SYS_tkill,
        ] {
            assert_eq!(evaluate(number, 100, 100, arch), deny);
        }
        for number in [libc::SYS_process_vm_readv, libc::SYS_tgkill] {
            assert_eq!(evaluate(number, 100, 100, arch), libc::SECCOMP_RET_ALLOW);
            assert_eq!(evaluate(number, 100, 101, arch), deny);
        }
        for number in [
            libc::SYS_futex,
            libc::SYS_mmap,
            libc::SYS_mprotect,
            libc::SYS_memfd_create,
            libc::SYS_rt_sigreturn,
            libc::SYS_getpid,
            libc::SYS_pread64,
            libc::SYS_exit,
        ] {
            assert_eq!(evaluate(number, 100, 101, arch), libc::SECCOMP_RET_ALLOW);
        }
        assert_eq!(evaluate(libc::SYS_futex, 100, 100, 0), deny);
    }

    #[test]
    fn execution_filter_is_thread_local_and_rejects_real_exec() {
        let attempt = || {
            syscall(
                libc::SYS_execve as u64,
                [
                    c"/a64shim-definitely-missing-executable".as_ptr() as u64,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            )
        };
        let parent_before = attempt();
        let child = std::thread::spawn(move || {
            ExecutionFilter::install().unwrap();
            assert_eq!(pid(), unsafe { libc::getpid() });
            assert_eq!(attempt(), -i64::from(libc::EPERM));
        });
        child.join().unwrap();
        assert_eq!(attempt(), parent_before);
    }
}
