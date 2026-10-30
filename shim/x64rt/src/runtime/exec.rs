//! 以当前 x64rt 重新执行目标；Sentry 负责真实 exec 的进程与地址空间生命周期。
use super::syscall::{Result, X64_AT_FDCWD, X64_AT_SYMLINK_NOFOLLOW, copy_from_user, error_number};
use std::{
    ffi::{CString, OsString},
    fs::File,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::Path,
};

type ExecResult<T> = core::result::Result<T, i64>;

const PATH_CAPACITY: usize = 4096;
const ARGUMENT_CAPACITY: usize = 128 * 1024;
const ARGUMENT_BUDGET: usize = 2 * 1024 * 1024;
const PAGE_SIZE: u64 = 4096;
const X64_AT_EMPTY_PATH: u64 = 0x1000;

enum Target {
    Path(CString),
    Descriptor { file: OwnedFd, execfn: CString },
}

pub(super) fn execute(path: u64, argv: u64, envp: u64) -> Result {
    let mut path_budget = usize::MAX;
    let target = read_string(path, PATH_CAPACITY, libc::ENAMETOOLONG, &mut path_budget)?;
    if target.as_bytes().is_empty() {
        return Err(error_number(libc::ENOENT));
    }
    execute_with_target(target, argv, envp)
}

pub(super) fn execute_at(dirfd: u64, path: u64, argv: u64, envp: u64, flags: u64) -> Result {
    if flags & !(X64_AT_EMPTY_PATH | X64_AT_SYMLINK_NOFOLLOW) != 0 {
        return Err(error_number(libc::EINVAL));
    }
    let mut path_budget = usize::MAX;
    let target = read_string(path, PATH_CAPACITY, libc::ENAMETOOLONG, &mut path_budget)?;
    if target.as_bytes().is_empty() && flags & X64_AT_EMPTY_PATH == 0 {
        return Err(error_number(libc::ENOENT));
    }
    if flags != 0 {
        return execute_at_descriptor(dirfd, target, argv, envp, flags);
    }
    if target.as_bytes().starts_with(b"/") || dirfd == X64_AT_FDCWD as u64 {
        return execute_with_target(target, argv, envp);
    }
    let directory = std::fs::read_link(format!("/proc/self/fd/{dirfd}")).map_err(io_error)?;
    let target = CString::new(
        directory
            .join(OsString::from_vec(target.into_bytes()))
            .as_os_str()
            .as_bytes(),
    )
    .map_err(|_| error_number(libc::EINVAL))?;
    execute_with_target(target, argv, envp)
}

fn execute_at_descriptor(dirfd: u64, target: CString, argv: u64, envp: u64, flags: u64) -> Result {
    let directory = dirfd as i32;
    let (file, execfn) = if target.as_bytes().is_empty() {
        // SAFETY: fcntl只复制dirfd引用的打开文件描述，返回由本分支独占的新FD。
        let fd = unsafe { libc::fcntl(directory, libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(error_number(last_error()));
        }
        // SAFETY: 上一调用成功返回的新FD由original独占。
        let original = unsafe { OwnedFd::from_raw_fd(fd) };
        if flags & X64_AT_SYMLINK_NOFOLLOW != 0 {
            // SAFETY: fstat只写入有效的本地stat，并借用仍存活的original。
            let mut metadata: libc::stat = unsafe { core::mem::zeroed() };
            if unsafe { libc::fstat(original.as_raw_fd(), &raw mut metadata) } != 0 {
                return Err(error_number(last_error()));
            }
            if metadata.st_mode & libc::S_IFMT == libc::S_IFLNK {
                return Err(error_number(libc::ELOOP));
            }
        }
        let file =
            File::open(format!("/proc/self/fd/{}", original.as_raw_fd())).map_err(io_error)?;
        (file.into(), descriptor_name(directory, None))
    } else {
        let mut open_flags = libc::O_RDONLY | libc::O_CLOEXEC;
        if flags & X64_AT_SYMLINK_NOFOLLOW != 0 {
            open_flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: target以NUL结尾且在调用期间存活；openat返回独立的新FD。
        let fd = unsafe { libc::openat(directory, target.as_ptr(), open_flags, 0) };
        if fd < 0 {
            return Err(error_number(last_error()));
        }
        // SAFETY: openat成功返回的新FD由本Target独占并随exec失败或装载完成关闭。
        let file = unsafe { OwnedFd::from_raw_fd(fd) };
        let execfn = if target.as_bytes().starts_with(b"/") {
            target.clone()
        } else {
            descriptor_name(directory, Some(&target))
        };
        (file, execfn)
    };
    execute_target(Target::Descriptor { file, execfn }, argv, envp)
}

fn descriptor_name(directory: i32, target: Option<&CString>) -> CString {
    let mut name = format!("/dev/fd/{directory}").into_bytes();
    if let Some(target) = target {
        name.push(b'/');
        name.extend_from_slice(target.as_bytes());
    }
    CString::new(name).expect("descriptor execfn has no NUL")
}

fn execute_with_target(target: CString, argv: u64, envp: u64) -> Result {
    execute_target(Target::Path(target), argv, envp)
}

fn execute_target(target: Target, argv: u64, envp: u64) -> Result {
    let executable = std::env::current_exe().map_err(io_error)?;
    let mut budget = ARGUMENT_BUDGET;
    let arguments = read_vector(argv, &mut budget)?;
    let environment = read_vector(envp, &mut budget)?;
    let mut command = Vec::with_capacity(arguments.len() + 5);
    command.push(os_string(&executable)?);
    let mut descriptor = None;
    match target {
        Target::Path(target) => {
            command.push(CString::new("--exec").unwrap());
            command.push(target);
        }
        Target::Descriptor { file, execfn } => {
            command.push(CString::new("--exec-fd").unwrap());
            command.push(CString::new(file.as_raw_fd().to_string()).unwrap());
            command.push(execfn);
            descriptor = Some(file);
        }
    }
    command.extend(arguments);
    if let Some(file) = &descriptor {
        // SAFETY: file拥有该FD；清除内部传输FD的CLOEXEC，不改变调用方原FD。
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) } != 0 {
            return Err(error_number(last_error()));
        }
    }
    let command = pointers(&command);
    let environment = pointers(&environment);
    // SAFETY: 三个指针数组均以空指针结尾，字符串和数组在execve调用期间保持存活。
    unsafe { libc::execve(command[0], command.as_ptr(), environment.as_ptr()) };
    // SAFETY: execve只在失败时返回，并已在当前A64线程设置errno。
    Err(error_number(last_error()))
}

fn last_error() -> i32 {
    // SAFETY: 仅在失败的原生libc/syscall返回后读取当前线程errno。
    unsafe { *libc::__errno_location() }
}

fn read_vector(address: u64, budget: &mut usize) -> ExecResult<Vec<CString>> {
    let mut values = Vec::new();
    if address == 0 {
        return Ok(values);
    }
    for index in 0u64.. {
        if *budget < 8 {
            return Err(error_number(libc::E2BIG));
        }
        *budget -= 8;
        let offset = index
            .checked_mul(8)
            .and_then(|offset| address.checked_add(offset))
            .ok_or_else(|| error_number(libc::EFAULT))?;
        let mut bytes = [0; 8];
        copy_from_user(offset, &mut bytes)?;
        let pointer = u64::from_ne_bytes(bytes);
        if pointer == 0 {
            break;
        }
        values.push(read_string(
            pointer,
            ARGUMENT_CAPACITY,
            libc::E2BIG,
            budget,
        )?);
    }
    Ok(values)
}

fn read_string(
    address: u64,
    capacity: usize,
    error: i32,
    budget: &mut usize,
) -> ExecResult<CString> {
    let mut value = Vec::new();
    loop {
        if value.len() == capacity {
            return Err(error_number(error));
        }
        let current = address
            .checked_add(value.len() as u64)
            .ok_or_else(|| error_number(libc::EFAULT))?;
        let page_remaining = (PAGE_SIZE - (current & (PAGE_SIZE - 1))) as usize;
        let length = (capacity - value.len()).min(256).min(page_remaining);
        let mut bytes = [0; 256];
        copy_from_user(current, &mut bytes[..length])?;
        let consumed = bytes[..length]
            .iter()
            .position(|byte| *byte == 0)
            .map_or(length, |position| position + 1);
        if *budget < consumed {
            return Err(error_number(libc::E2BIG));
        }
        *budget -= consumed;
        let terminated = consumed < length || bytes[consumed - 1] == 0;
        value.extend_from_slice(&bytes[..consumed - usize::from(terminated)]);
        if terminated {
            return CString::new(value).map_err(|_| error_number(libc::EINVAL));
        }
    }
}

fn os_string(value: &Path) -> ExecResult<CString> {
    CString::new(value.as_os_str().as_bytes()).map_err(|_| error_number(libc::EINVAL))
}

fn pointers(values: &[CString]) -> Vec<*const libc::c_char> {
    let mut pointers = values
        .iter()
        .map(|value| value.as_ptr())
        .collect::<Vec<_>>();
    pointers.push(std::ptr::null());
    pointers
}

fn io_error(error: std::io::Error) -> i64 {
    error_number(error.raw_os_error().unwrap_or(libc::ENOENT))
}
