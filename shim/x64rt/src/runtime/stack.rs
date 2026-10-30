//! x64 初始栈：argv/envp、随机数、程序入口和最小 auxv。
use super::loader::MappedImage;
use crate::elf::Image;
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

const STACK_BYTES: usize = 1024 * 1024;
const AT_NULL: u64 = 0;
const AT_BASE: u64 = 2;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;

pub struct GuestStack {
    base: u64,
    cursor: u64,
}

impl GuestStack {
    pub fn new() -> Result<Self, String> {
        // SAFETY: 请求新的匿名RW栈，不指定固定地址，也不覆盖任何现有映射。
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                STACK_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(format!(
                "mmap x64 stack: {}",
                std::io::Error::last_os_error()
            ));
        }
        let base = base as u64;
        Ok(Self {
            base,
            cursor: base + STACK_BYTES as u64,
        })
    }

    fn push(&mut self, bytes: &[u8]) -> Result<u64, String> {
        if bytes.len() > self.cursor as usize - self.base as usize {
            return Err("x64 initial stack exceeds its mapping".into());
        }
        self.cursor -= bytes.len() as u64;
        // SAFETY: cursor刚向栈内移动，整个输入范围都位于当前RW映射；输入不与其重叠。
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.cursor as *mut u8, bytes.len());
        }
        Ok(self.cursor)
    }

    fn string(&mut self, value: &OsStr) -> Result<u64, String> {
        use std::os::unix::ffi::OsStrExt;
        let bytes = value.as_bytes();
        if bytes.contains(&0) {
            return Err("x64 argument contains NUL".into());
        }
        let mut terminated = Vec::with_capacity(bytes.len() + 1);
        terminated.extend_from_slice(bytes);
        terminated.push(0);
        self.push(&terminated)
    }

    pub fn finish(
        mut self,
        arguments: &[OsString],
        environment: &[OsString],
        image: &MappedImage,
        execfn: &Path,
    ) -> Result<u64, String> {
        let mut argv = Vec::with_capacity(arguments.len());
        for argument in arguments {
            argv.push(self.string(argument)?);
        }
        let mut envp = Vec::with_capacity(environment.len());
        for variable in environment {
            envp.push(self.string(variable)?);
        }
        let mut random_bytes = [0u8; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut random_bytes))
            .map_err(|error| format!("read /dev/urandom for AT_RANDOM: {error}"))?;
        let random = self.push(&random_bytes)?;
        let execfn = self.string(execfn.as_os_str())?;
        // SAFETY: 这些只读libc查询只返回当前guest任务的标量身份和时钟参数。
        let (uid, euid, gid, egid, clock) = unsafe {
            (
                libc::getuid(),
                libc::geteuid(),
                libc::getgid(),
                libc::getegid(),
                libc::sysconf(libc::_SC_CLK_TCK),
            )
        };
        if clock <= 0 {
            return Err(format!("invalid clock tick for auxv: {clock}"));
        }
        let auxv = [
            (AT_PHDR, image.phdr),
            (AT_PHENT, u64::from(image.phent)),
            (AT_PHNUM, u64::from(image.phnum)),
            (AT_PAGESZ, 4096),
            (AT_BASE, 0),
            (AT_ENTRY, image.entry),
            (AT_UID, u64::from(uid)),
            (AT_EUID, u64::from(euid)),
            (AT_GID, u64::from(gid)),
            (AT_EGID, u64::from(egid)),
            (AT_CLKTCK, clock as u64),
            (AT_SECURE, 0),
            (AT_RANDOM, random),
            (AT_EXECFN, execfn),
            (AT_NULL, 0),
        ];
        let mut words = Vec::new();
        words.push(argv.len() as u64);
        words.extend(argv);
        words.push(0);
        words.extend(envp);
        words.push(0);
        for (kind, value) in auxv {
            words.extend([kind, value]);
        }
        let bytes = words.len() * size_of::<u64>();
        if bytes > self.cursor as usize - self.base as usize {
            return Err("x64 initial stack words exceed their mapping".into());
        }
        let rsp = Image::align_down(self.cursor - bytes as u64);
        for (index, value) in words.into_iter().enumerate() {
            // SAFETY: rsp位于当前栈映射且按u64对齐；每次写入都在预留的words范围内。
            unsafe {
                (rsp as *mut u64).add(index).write(value);
            }
        }
        Ok(rsp)
    }
}
