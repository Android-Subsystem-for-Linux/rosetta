//! 宿主系统调用、计时与原生映射。客体 syscall 不经过这里。
#![allow(unsafe_code)]

use crate::abi::HostAddress;
use crate::cbinding::ndk_signals as ndk;
use core::sync::atomic::{AtomicU64, Ordering};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

#[cfg(feature = "probe")]
static RECEIVE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "probe")]
pub fn probe_receive_interrupts() -> u64 {
    RECEIVE_INTERRUPTS.load(Ordering::Relaxed)
}

pub fn hardware_capabilities() -> u64 {
    unsafe { libc::getauxval(libc::AT_HWCAP) as u64 }
}

#[cfg(feature = "probe")]
fn call_go_probe(symbol: &core::ffi::CStr) -> io::Result<()> {
    let library = unsafe { libc::dlopen(c"libgoprobe.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if library.is_null() {
        return Err(io::Error::other("未找到 Go 信号探针库"));
    }
    // Go 的线程与信号处置覆盖进程寿命,此库不做 dlclose。
    let address = unsafe { libc::dlsym(library, symbol.as_ptr()) };
    if address.is_null() {
        return Err(io::Error::other("缺少 Go 信号探针入口"));
    }
    let function: crate::cbinding::ndk_signals::a64_probe_go_fn =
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
    // 它所依据的公开属性接口,仍由 NDK 头文件生成外部声明。
    let mut version = [0u8; crate::cbinding::ndk_signals::PROP_VALUE_MAX as usize];
    let length = unsafe {
        crate::cbinding::ndk_signals::__system_property_get(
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

pub fn peer_same_uid(fd: &OwnedFd) -> bool {
    let mut credentials: libc::ucred = unsafe { core::mem::zeroed() };
    let mut length = core::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    result == 0
        && length as usize == core::mem::size_of::<libc::ucred>()
        && credentials.uid == unsafe { libc::getuid() }
}

pub fn peer_created_by(fd: &OwnedFd, trusted_uid: u32) -> bool {
    rustix::net::sockopt::socket_peercred(fd)
        .is_ok_and(|credentials| credentials.uid.as_raw() == trusted_uid)
}

pub fn receive_fd(fd: &OwnedFd) -> io::Result<OwnedFd> {
    #[repr(align(8))]
    struct Control([u8; 32]);
    let mut byte = 0u8;
    let mut vector = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut control = Control([0; 32]);
    let mut message: libc::msghdr = unsafe { core::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    message.msg_controllen = 32;
    let result = loop {
        message.msg_controllen = control.0.len();
        message.msg_flags = 0;
        let result = syscall(
            libc::SYS_recvmsg as u64,
            [
                fd.as_raw_fd() as u64,
                &mut message as *mut libc::msghdr as u64,
                libc::MSG_CMSG_CLOEXEC as u64,
                0,
                0,
                0,
            ],
        );
        if result != -i64::from(libc::EINTR) {
            break result;
        }
        // 控制信号不能让未消费的 SCM_RIGHTS 遗留给下一份 mmap。
        // 只有真实读到这一包或通道失败才结束本次有序交付。
        #[cfg(feature = "probe")]
        RECEIVE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(-result as i32));
    }
    let mut received = Vec::new();
    let mut offset = 0usize;
    let used = message.msg_controllen as usize;
    if used > 32 {
        return Err(io::Error::from_raw_os_error(libc::EPROTO));
    }
    let mut shape = true;
    while offset + 16 <= used {
        let header = unsafe { ptr_read_control::<libc::cmsghdr>(&control.0, offset) };
        let length = header.cmsg_len as usize;
        if length < 16 || length > used - offset {
            shape = false;
            break;
        }
        if header.cmsg_level != libc::SOL_SOCKET
            || header.cmsg_type != libc::SCM_RIGHTS
            || (length - 16) % 4 != 0
        {
            shape = false;
            break;
        }
        for at in (offset + 16..offset + length).step_by(4) {
            let raw = unsafe { ptr_read_control::<i32>(&control.0, at) };
            if raw >= 0 {
                received.push(unsafe { OwnedFd::from_raw_fd(raw) });
            } else {
                shape = false;
            }
        }
        offset += (length + 7) & !7;
    }
    if !shape
        || result != 1
        || byte != 1
        || offset != used
        || received.len() != 1
        || message.msg_flags & libc::MSG_CTRUNC != 0
    {
        return Err(io::Error::from_raw_os_error(libc::EPROTO));
    }
    Ok(received.pop().expect("恰好一个 FD"))
}

/// 设备探针模拟 S4 的发送侧,与产品接收侧使用相同的单 FD 报文。
#[cfg(feature = "probe")]
pub fn probe_send_fd(socket: &OwnedFd, file: &impl AsRawFd) -> io::Result<()> {
    #[repr(align(8))]
    struct Control([u8; 32]);
    let mut byte = 1u8;
    let mut vector = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut control = Control([0; 32]);
    let mut message: libc::msghdr = unsafe { core::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(4) } as _;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(4) as _;
        libc::CMSG_DATA(header)
            .cast::<i32>()
            .write(file.as_raw_fd());
    }
    loop {
        let result = syscall(
            libc::SYS_sendmsg as u64,
            [
                socket.as_raw_fd() as u64,
                &message as *const libc::msghdr as u64,
                libc::MSG_NOSIGNAL as u64,
                0,
                0,
                0,
            ],
        );
        if result == -i64::from(libc::EINTR) {
            continue;
        }
        return if result == 1 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(if result < 0 {
                -result as i32
            } else {
                libc::EPROTO
            }))
        };
    }
}
unsafe fn ptr_read_control<T: Copy>(data: &[u8], offset: usize) -> T {
    unsafe { data.as_ptr().add(offset).cast::<T>().read_unaligned() }
}
pub fn file_bytes(fd: &OwnedFd, offset: u64, bytes: &mut [u8]) -> io::Result<usize> {
    loop {
        let result = unsafe {
            libc::pread(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len(), offset as libc::off_t)
        };
        if result >= 0 { return Ok(result as usize); }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) { return Err(error); }
    }
}
/// 只读取本进程投影,不附着其他进程。内核 copy_from_user 的短读/EFAULT
/// 不会让执行端因不可读页或已截断的 backing 收到 SIGSEGV/SIGBUS。
pub fn native_bytes(address: HostAddress, bytes: &mut [u8]) -> io::Result<usize> {
    if unsafe { source_copy(bytes.as_mut_ptr(), address.0 as *const u8, bytes.len()) } != 0 {
        return Ok(bytes.len());
    }
    use crate::cbinding::ndk_sockets as sockets;
    let local = sockets::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() as _ };
    let remote = sockets::iovec { iov_base: address.0 as *mut _, iov_len: bytes.len() as _ };
    loop {
        let result = unsafe { sockets::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
        if result >= 0 { return Ok(result as usize); }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) { return Err(error); }
    }
}
pub fn native_source_pages(addresses: &[HostAddress], words: &mut Vec<u32>) -> bool {
    words.resize(addresses.len() * 1024, 0);
    for (index, page) in addresses.iter().enumerate() {
        if unsafe { source_copy(words.as_mut_ptr().add(index * 1024).cast(), page.0 as *const u8, 4096) } == 0 {
            return false;
        }
    }
    true
}
pub fn native_source_equal(address: HostAddress, expected: &[u32]) -> bool {
    unsafe { source_equal(address.0 as *const u8, expected.as_ptr().cast(), expected.len() * 4) != 0 }
}
#[unsafe(naked)]
unsafe extern "C" fn source_equal(_src: *const u8, _expected: *const u8, _bytes: usize) -> u32 {
    core::arch::naked_asm!(
        "hint #34", "cmp x2, #64", "b.lo 3f",
        ".global a64_source_equal64a", ".hidden a64_source_equal64a", "a64_source_equal64a:", "ldp q0, q1, [x0]",
        ".global a64_source_equal64b", ".hidden a64_source_equal64b", "a64_source_equal64b:", "ldp q2, q3, [x0, #32]",
        "ldp q4, q5, [x1]", "ldp q6, q7, [x1, #32]",
        "eor v0.16b, v0.16b, v4.16b", "eor v1.16b, v1.16b, v5.16b",
        "eor v2.16b, v2.16b, v6.16b", "eor v3.16b, v3.16b, v7.16b",
        "orr v0.16b, v0.16b, v1.16b", "orr v2.16b, v2.16b, v3.16b", "orr v0.16b, v0.16b, v2.16b",
        "umaxv b0, v0.16b", "umov w9, v0.b[0]", "cbnz w9, a64_source_failure",
        "add x0, x0, #64", "add x1, x1, #64", "sub x2, x2, #64", "cmp x2, #64", "b.hs a64_source_equal64a",
        "3:", "cmp x2, #16", "b.lo 4f",
        ".global a64_source_equal16", ".hidden a64_source_equal16", "a64_source_equal16:", "ldr q0, [x0], #16",
        "ldr q1, [x1], #16", "eor v0.16b, v0.16b, v1.16b", "umaxv b0, v0.16b", "umov w9, v0.b[0]",
        "cbnz w9, a64_source_failure", "sub x2, x2, #16", "cmp x2, #16", "b.hs a64_source_equal16",
        "4:", "cmp x2, #4", "b.lo 5f",
        ".global a64_source_equal4", ".hidden a64_source_equal4", "a64_source_equal4:", "ldr w3, [x0], #4",
        "ldr w4, [x1], #4", "cmp w3, w4", "b.ne a64_source_failure", "sub x2, x2, #4", "cmp x2, #4", "b.hs a64_source_equal4",
        "5:", "cbz x2, 6f",
        ".global a64_source_equal1", ".hidden a64_source_equal1", "a64_source_equal1:", "ldrb w3, [x0], #1",
        "ldrb w4, [x1], #1", "cmp w3, w4", "b.ne a64_source_failure", "sub x2, x2, #1", "cbnz x2, a64_source_equal1",
        "6:", "mov w0, #1", "ret",
    );
}

/// 叶复制函数不改变栈和 callee-save。仅三个源 load 的同步故障可由
/// signal 重定位到失败返回;不使用 longjmp 跨越 Rust 析构/锁帧。
#[unsafe(naked)]
unsafe extern "C" fn source_copy(_dst: *mut u8, _src: *const u8, _bytes: usize) -> u32 {
    core::arch::naked_asm!(
        "hint #34", "cmp x2, #128", "b.lo 5f",
        ".global a64_source_load128a", ".hidden a64_source_load128a", "a64_source_load128a:",
        "ldp q0, q1, [x1]",
        ".global a64_source_load128b", ".hidden a64_source_load128b", "a64_source_load128b:",
        "ldp q2, q3, [x1, #32]",
        ".global a64_source_load128c", ".hidden a64_source_load128c", "a64_source_load128c:",
        "ldp q4, q5, [x1, #64]",
        ".global a64_source_load128d", ".hidden a64_source_load128d", "a64_source_load128d:",
        "ldp q6, q7, [x1, #96]",
        "stp q0, q1, [x0]", "stp q2, q3, [x0, #32]", "stp q4, q5, [x0, #64]", "stp q6, q7, [x0, #96]",
        "add x0, x0, #128", "add x1, x1, #128", "sub x2, x2, #128",
        "cmp x2, #128", "b.hs a64_source_load128a",
        "5:", "cmp x2, #16", "b.lo 2f",
        ".global a64_source_load16", ".hidden a64_source_load16", "a64_source_load16:",
        "ldr q0, [x1], #16", "str q0, [x0], #16", "sub x2, x2, #16",
        "cmp x2, #16", "b.hs a64_source_load16",
        "2:", "cmp x2, #4", "b.lo 3f",
        ".global a64_source_load4", ".hidden a64_source_load4", "a64_source_load4:",
        "ldr w3, [x1], #4", "str w3, [x0], #4", "sub x2, x2, #4",
        "cmp x2, #4", "b.hs a64_source_load4",
        "3:", "cbz x2, 4f",
        ".global a64_source_load1", ".hidden a64_source_load1", "a64_source_load1:",
        "ldrb w3, [x1], #1", "strb w3, [x0], #1", "sub x2, x2, #1", "cbnz x2, a64_source_load1",
        "4:", "mov w0, #1", "ret",
        ".global a64_source_failure", ".hidden a64_source_failure", "a64_source_failure:",
        "mov w0, #0", "ret",
    );
}
#[unsafe(naked)]
pub unsafe extern "C" fn source_read_fixup(_pc: u64) -> u64 {
    core::arch::naked_asm!(
        "hint #34",
        "adrp x9, a64_source_equal64a", "add x9, x9, :lo12:a64_source_equal64a", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_equal64b", "add x9, x9, :lo12:a64_source_equal64b", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_equal16", "add x9, x9, :lo12:a64_source_equal16", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_equal4", "add x9, x9, :lo12:a64_source_equal4", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_equal1", "add x9, x9, :lo12:a64_source_equal1", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load128a", "add x9, x9, :lo12:a64_source_load128a", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load128b", "add x9, x9, :lo12:a64_source_load128b", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load128c", "add x9, x9, :lo12:a64_source_load128c", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load128d", "add x9, x9, :lo12:a64_source_load128d", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load16", "add x9, x9, :lo12:a64_source_load16", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load4", "add x9, x9, :lo12:a64_source_load4", "cmp x0, x9", "b.eq 2f",
        "adrp x9, a64_source_load1", "add x9, x9, :lo12:a64_source_load1", "cmp x0, x9", "b.eq 2f",
        "mov x0, #0", "ret",
        "2:", "adrp x0, a64_source_failure", "add x0, x0, :lo12:a64_source_failure", "ret",
    );
}

#[cfg(feature = "probe")]
pub struct NativeReadProbe;
#[cfg(feature = "probe")]
impl NativeReadProbe {
    pub fn run() -> io::Result<()> {
        super::signal::install().map_err(io::Error::other)?;
        let source = Box::new([[17u32; 1024], [23; 1024], [29; 1024]]);
        let first = HostAddress(source[0].as_ptr() as u64);
        let last = HostAddress(source[2].as_ptr() as u64);
        let mut words = Vec::new();
        if !native_source_equal(first, &source[0]) || native_source_equal(first, &source[2])
            || native_source_equal(HostAddress(0), &source[0]) {
            return Err(io::Error::other("原生范围比较不正确"));
        }
        if !native_source_pages(&[first, last], &mut words)
            || words[..1024] != source[0] || words[1024..] != source[2] {
            return Err(io::Error::other("本进程非连续源页读取不正确"));
        }
        if native_source_pages(&[first, HostAddress(0)], &mut words) {
            return Err(io::Error::other("不可读的第二页被接受为完整快照"));
        }
        if !native_source_pages(&[last, first], &mut words)
            || words[..1024] != source[2] || words[1024..] != source[0] {
            return Err(io::Error::other("失败后的重用保留了旧数据"));
        }
        let guard = crate::abi::shm::Region::anonymous(8192).map_err(io::Error::from)?;
        let boundary = guard.address().0 + 4096;
        if protect(HostAddress(boundary), 4096, 0) != 0 { return Err(io::Error::last_os_error()); }
        let mut output = [0u8; 128];
        // 每个批量 load 的故障点、16/4/1 字节尾部都必须失败返回。
        for (before, bytes) in [(32, 128), (64, 128), (96, 128), (8, 16), (2, 4), (0, 1)] {
            if unsafe { source_copy(output.as_mut_ptr(), (boundary - before) as *const u8, bytes) } != 0 {
                return Err(io::Error::other("部分跨入不可读页的复制被接受"));
            }
        }
        let raw = syscall(libc::SYS_memfd_create as u64, [c"source-truncate-probe".as_ptr() as u64,
            libc::MFD_CLOEXEC as u64, 0, 0, 0, 0]);
        if raw < 0 { return Err(io::Error::from_raw_os_error(-raw as i32)); }
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw as i32) });
        file.set_len(4096)?;
        let mapping = crate::abi::shm::Region::map_file(&file, 0, 4096, true).map_err(io::Error::from)?;
        file.set_len(0)?;
        if native_source_pages(&[mapping.address()], &mut words) {
            return Err(io::Error::other("截断 backing 的 SIGBUS 被接受为完整快照"));
        }
        Ok(())
    }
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
pub fn watch_wakeup_fd() -> io::Result<OwnedFd> {
    rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .map_err(io::Error::from)
}
pub fn wake_peer_watch(fd: &OwnedFd) {
    loop {
        match rustix::io::write(fd, &1u64.to_ne_bytes()) {
            Err(rustix::io::Errno::INTR) => continue,
            _ => return,
        }
    }
}
/// 只观察控制端消失,不消费 FD 数据。HUP 与正常停止有不同语义。
pub fn wait_peer_death(
    peer: &OwnedFd,
    wakeup: &OwnedFd,
    stop: &core::sync::atomic::AtomicBool,
) -> bool {
    let mut fds = [
        libc::pollfd {
            fd: peer.as_raw_fd(),
            events: 0,
            revents: 0,
        },
        libc::pollfd {
            fd: wakeup.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        let result = syscall(
            libc::SYS_ppoll as u64,
            [fds.as_mut_ptr() as u64, 2, 0, 0, 8, 0],
        );
        if result == -i64::from(libc::EINTR) {
            continue;
        }
        if stop.load(Ordering::Acquire) || fds[1].revents != 0 {
            return false;
        }
        if result < 0 || fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return true;
        }
    }
}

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
// 切碎。这不安装信号处理器、不创建线程，也不预加载 worker 进程。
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
    // 此路径只用于宿主检查;可执行的 worker 仍要求 Linux A64 ABI。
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

/// 已由 Binder 授权的预连接控制端点。只导出本进程的原始 tgkill,
/// 不承载映射 FD、不导出可信 System 业务。
pub struct ControlServer {
    connection: zbus::Connection,
}

/// 握手与 Binder attach 并行,创建 guest 线程前才等待完成。
pub struct ControlRuntime {
    socket: OwnedFd,
    state: std::sync::Arc<(std::sync::Mutex<Option<Result<(), String>>>, std::sync::Condvar)>,
    stopping: std::sync::Arc<core::sync::atomic::AtomicBool>,
    join: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl ControlRuntime {
    pub fn start(fd: OwnedFd, trusted_uid: u32) -> io::Result<Self> {
        let socket = rustix::io::fcntl_dupfd_cloexec(&fd, 0)?;
        let state = std::sync::Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
        let stopping = std::sync::Arc::new(core::sync::atomic::AtomicBool::new(false));
        let ready = std::sync::Arc::clone(&state);
        let stop = std::sync::Arc::clone(&stopping);
        let join = std::thread::Builder::new().name("a64-control".into()).spawn(move || {
            futures_lite::future::block_on(async {
                let server = ControlServer::start(fd, trusted_uid).await;
                *ready.0.lock().expect("控制握手锁损坏") = Some(server.as_ref()
                    .map(|_| ()).map_err(|error| error.to_string()));
                ready.1.notify_all();
                if let Ok(server) = server {
                    server.closed().await;
                    if !stop.load(Ordering::Acquire) {
                        fatal("System 控制连接已关闭");
                    }
                }
            });
        })?;
        Ok(Self { socket, state, stopping, join: std::sync::Mutex::new(Some(join)) })
    }

    pub fn ready(&self) -> io::Result<()> {
        let state = self.state.0.lock().expect("控制握手锁损坏");
        let (state, _) = self.state.1.wait_timeout_while(state, std::time::Duration::from_secs(6),
            |state| state.is_none()).expect("控制握手等待损坏");
        match state.as_ref() {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(io::Error::other(error.clone())),
            None => Err(io::Error::from_raw_os_error(libc::ETIMEDOUT)),
        }
    }

    pub fn stop(&self) {
        // 串行 join,所有 stop 调用者都等待同一次线程回收。
        let mut join = self.join.lock().expect("控制线程表损坏");
        self.stopping.store(true, Ordering::Release);
        shutdown(&self.socket);
        if let Some(thread) = join.take() { let _ = thread.join(); }
    }
}

impl Drop for ControlRuntime {
    fn drop(&mut self) { self.stop(); }
}

impl ControlServer {
    pub async fn start(fd: OwnedFd, trusted_uid: u32) -> io::Result<Self> {
        let credentials = rustix::net::sockopt::socket_peercred(&fd)?;
        if credentials.uid.as_raw() != trusted_uid {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let stream = std::os::unix::net::UnixStream::from(fd);
        let builder = zbus::connection::Builder::async_io_unix_stream(stream)
            .server(zbus::Guid::generate())
            .map_err(io::Error::other)?
            .p2p()
            .auth_mechanism(zbus::AuthMechanism::External)
            .max_queued(32)
            .serve_at("/com/github/rosetta/Sandbox", SandboxControl)
            .map_err(io::Error::other)?;
        let connection = futures_lite::future::race(
            async { builder.build().await.map_err(io::Error::other) },
            async {
                async_io::Timer::after(std::time::Duration::from_secs(5)).await;
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            },
        ).await?;
        Ok(Self { connection })
    }

    pub async fn closed(&self) {
        self.connection.closed().await;
    }

    pub async fn close(self) -> io::Result<()> {
        self.connection.close().await.map_err(io::Error::other)
    }
}

struct SandboxControl;

#[zbus::interface(name = "com.github.rosetta.SandboxControl1")]
impl SandboxControl {
    fn tgkill(&self, tgid: i32, tid: i32, signo: i32) -> i32 {
        if tgid != pid() { return libc::EINVAL; }
        let result = syscall(libc::SYS_tgkill as u64,
            [tgid as i64 as u64, tid as i64 as u64, signo as i64 as u64, 0, 0, 0]);
        if result < 0 { -result as i32 } else { 0 }
    }
}

/// 接管生成绑定交付的缓存 FD;负值表示未命中/宿主暂不可用。
pub fn cache_file(fd: i32) -> io::Result<Option<std::fs::File>> {
    if fd < 0 { return Ok(None); }
    let mut fds = take_fds(vec![fd])?;
    Ok(Some(std::fs::File::from(fds.pop().expect("缓存 FD"))))
}

/// Go 管道 FD 保留 nonblocking。用有界 poll 处理背压,不把 EAGAIN
/// 当部分记录上传成功,也不让缓存写线程无限阻塞停止。
pub fn write_cache_record(fd: i32, parts: &[&[u8]]) -> io::Result<bool> {
    let Some(file) = cache_file(fd)? else { return Ok(false); };
    let _signals = CachePipeMask::new()?;
    let flags = rustix::fs::fcntl_getfl(&file)?;
    rustix::fs::fcntl_setfl(&file, flags | rustix::fs::OFlags::NONBLOCK)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for part in parts {
        let mut bytes = *part;
        while !bytes.is_empty() {
            match rustix::io::write(&file, bytes) {
                Ok(0) => return Err(io::Error::from_raw_os_error(libc::EPIPE)),
                Ok(count) => bytes = &bytes[count..],
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() { return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT)); }
                    let timeout = rustix::event::Timespec { tv_sec: remaining.as_secs() as i64, tv_nsec: remaining.subsec_nanos() as i64 };
                    let mut poll = [rustix::event::PollFd::new(&file, rustix::event::PollFlags::OUT)];
                    match rustix::event::poll(&mut poll, Some(&timeout)) {
                        Ok(0) => return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT)),
                        Ok(_) | Err(rustix::io::Errno::INTR) => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(true)
}

/// 关闭的上传管道只产生 EPIPE,不依赖 ART 对 SIGPIPE 的默认处置。
struct CachePipeMask {
    original: ndk::sigset_t,
    blocked: ndk::sigset_t,
    previously_blocked: bool,
}

impl CachePipeMask {
    fn new() -> io::Result<Self> {
        let mut original = unsafe { core::mem::zeroed() };
        let mut blocked = unsafe { core::mem::zeroed() };
        unsafe {
            ndk::sigemptyset(&mut blocked);
            ndk::sigaddset(&mut blocked, libc::SIGPIPE);
        }
        let error = unsafe { ndk::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut original) };
        if error != 0 { return Err(io::Error::from_raw_os_error(error)); }
        let previously_blocked = unsafe { ndk::sigismember(&original, libc::SIGPIPE) } == 1;
        Ok(Self { original, blocked, previously_blocked })
    }
}

impl Drop for CachePipeMask {
    fn drop(&mut self) {
        if !self.previously_blocked {
            let timeout = ndk::timespec { tv_sec: 0, tv_nsec: 0 };
            // 只移除本次 write 产生的待处理 SIGPIPE,保留原来的屏蔽语义。
            unsafe { ndk::sigtimedwait(&self.blocked, core::ptr::null_mut(), &timeout); }
        }
        unsafe { ndk::pthread_sigmask(libc::SIG_SETMASK, &self.original, core::ptr::null_mut()); }
    }
}

/// 专用原生管道探针:真实背压和默认 SIGPIPE 下的 EPIPE。
#[cfg(feature = "probe")]
pub struct CachePipeProbe;
#[cfg(feature = "probe")]
impl CachePipeProbe {
    fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1i32; 2];
        let result = syscall(libc::SYS_pipe2 as u64, [fds.as_mut_ptr() as u64, libc::O_CLOEXEC as u64, 0, 0, 0, 0]);
        if result < 0 { return Err(io::Error::from_raw_os_error(-result as i32)); }
        let mut owned = take_fds(fds.to_vec())?;
        let writer = owned.pop().expect("管道写端");
        Ok((owned.pop().expect("管道读端"), writer))
    }

    pub fn run() -> io::Result<usize> {
        use std::{io::Read, os::fd::IntoRawFd};
        let bytes: Vec<u8> = (0..(128 << 10)).map(|index| (index % 251) as u8).collect();
        let (reader, writer) = Self::pipe()?;
        let read = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let mut result = Vec::new();
            std::fs::File::from(reader).read_to_end(&mut result).map(|_| result)
        });
        if !write_cache_record(writer.into_raw_fd(), &[&bytes])? { return Err(io::Error::other("未上传")); }
        let received = read.join().map_err(|_| io::Error::other("管道读者 panic"))??;
        if received != bytes { return Err(io::Error::other("背压期间丢失字节")); }
        let (reader, writer) = Self::pipe()?;
        drop(reader);
        let default: ndk::sigaction = unsafe { core::mem::zeroed() };
        let mut original: ndk::sigaction = unsafe { core::mem::zeroed() };
        if unsafe { ndk::sigaction(libc::SIGPIPE, &default, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let result = write_cache_record(writer.into_raw_fd(), &[b"closed pipe"]);
        unsafe { ndk::sigaction(libc::SIGPIPE, &original, core::ptr::null_mut()); }
        if !matches!(result, Err(ref error) if error.raw_os_error() == Some(libc::EPIPE)) {
            return Err(io::Error::other("关闭管道没有返回 EPIPE"));
        }
        Ok(bytes.len())
    }
}
