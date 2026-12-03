//! Linux siginfo 的完整值；布局来自现有 UAPI 和唯一 Go ABI，不重定义 C union。

use crate::runtime::abi::*;
use core::mem;
use linux_raw_sys::general as linux;

const BYTES: usize = THREAD_CONTEXT_SIGNAL_INFO_SIZE;
const BASE: usize = THREAD_CONTEXT_SIGNAL_INFO_OFFSET;
const SIGNO: usize = THREAD_CONTEXT_SIGNAL_INFO__SIGNO_OFFSET - BASE;
const ERRNO: usize = THREAD_CONTEXT_SIGNAL_INFO__ERRNO_OFFSET - BASE;
const CODE: usize = THREAD_CONTEXT_SIGNAL_INFO__CODE_OFFSET - BASE;
const FIELDS: usize = THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET - BASE;

const _: () = {
    assert!(BYTES == 128);
    assert!(mem::size_of::<libc::siginfo_t>() == BYTES);
    assert!(mem::size_of::<linux::siginfo>() == BYTES);
    assert!(SIGNO == mem::offset_of!(libc::siginfo_t, si_signo));
    assert!(ERRNO == mem::offset_of!(libc::siginfo_t, si_errno));
    assert!(CODE == mem::offset_of!(libc::siginfo_t, si_code));
    assert!(FIELDS == mem::offset_of!(linux::siginfo__bindgen_ty_1__bindgen_ty_1, _sifields));
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalInfo {
    bytes: [u8; BYTES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    info: SignalInfo,
    /// 软件复刻的 guest 异常没有内核故障 PC，不能伪造一个地址。
    pub native_pc: Option<u64>,
    /// 原生故障保留实际 A64 ESR；虚拟取指异常使用明确构造的 IABT。
    /// 未提供对应异常信息的软件事件或缺席记录为 None。
    pub syndrome: Option<u64>,
}

impl Fault {
    pub(crate) fn kernel(signal: i32) -> Self {
        let mut info = SignalInfo::event(signal);
        info.bytes[CODE..CODE + 4].copy_from_slice(&libc::SI_KERNEL.to_ne_bytes());
        Self {
            info,
            native_pc: None,
            syndrome: None,
        }
    }
    pub fn info(&self) -> &SignalInfo {
        &self.info
    }
    pub fn signal(&self) -> i32 {
        self.info.signal()
    }
    pub fn code(&self) -> i32 {
        self.info.code()
    }
    pub fn address(&self) -> u64 {
        self.info.address()
    }
    pub(crate) fn software(signal: i32, code: i32, address: u64) -> Self {
        Self {
            info: SignalInfo::fault(signal, code, address),
            native_pc: None,
            syndrome: None,
        }
    }
    pub(crate) fn interrupt() -> Self {
        Self {
            info: SignalInfo::interrupt(),
            native_pc: None,
            syndrome: None,
        }
    }
    pub(super) fn native(info: SignalInfo, pc: u64, syndrome: Option<u64>) -> Self {
        Self {
            info,
            native_pc: Some(pc),
            syndrome,
        }
    }
}

impl SignalInfo {
    /// 只用于内核真实交付的原生信号，不能读取普通 Rust 构造值的 padding。
    ///
    /// # Safety
    /// 指针必须指向完整、已初始化的 128 字节 siginfo，且本次读取期间有效。
    /// Linux copy_siginfo_to_user 复制 kernel_siginfo 并清零其余 expansion；
    /// 直接从 handler 的原指针取字节，不先按 Rust struct 值拷贝而丢失 padding。
    pub(crate) unsafe fn from_kernel(info: *const libc::siginfo_t) -> Self {
        Self {
            bytes: unsafe { info.cast::<[u8; BYTES]>().read() },
        }
    }

    pub fn bytes(&self) -> &[u8; BYTES] {
        &self.bytes
    }

    pub fn signal(&self) -> i32 {
        self.signed(SIGNO)
    }

    pub fn errno(&self) -> i32 {
        self.signed(ERRNO)
    }

    pub fn code(&self) -> i32 {
        self.signed(CODE)
    }

    /// 仅当 signal/code 使用 Linux fault union 时有 si_addr 语义。
    pub fn address(&self) -> u64 {
        u64::from_ne_bytes(
            self.bytes[FIELDS..FIELDS + 8]
                .try_into()
                .expect("siginfo addr"),
        )
    }

    /// 只改变已知 fault union 的地址；其余128字节完整保留。
    pub(crate) fn with_fault_address(mut self, address: u64) -> Option<Self> {
        if !self.has_fault_address() {
            return None;
        }
        self.set_fault_address(address);
        Some(self)
    }

    pub(super) fn fault(signal: i32, code: i32, address: u64) -> Self {
        let mut info = Self::event(signal);
        info.bytes[CODE..CODE + 4].copy_from_slice(&code.to_ne_bytes());
        assert!(
            info.has_fault_address(),
            "software fault requires a known siginfo union"
        );
        info.set_fault_address(address);
        info
    }

    pub(crate) fn interrupt() -> Self {
        Self::event(libc::SIGCHLD)
    }

    pub(crate) fn syscall(number: u64, address: u64) -> Self {
        // Linux SignalInfo.SetCallAddr/SetSyscall/SetArch 均访问这个 UAPI union。
        let mut info = Self::event(libc::SIGSYS);
        info.bytes[CODE..CODE + 4].copy_from_slice(&(linux::SYS_SECCOMP as i32).to_ne_bytes());
        info.bytes[FIELDS..FIELDS + 8].copy_from_slice(&address.to_ne_bytes());
        info.bytes[FIELDS + 8..FIELDS + 12].copy_from_slice(&(number as u32).to_ne_bytes());
        info.bytes[FIELDS + 12..FIELDS + 16]
            .copy_from_slice(&linux_raw_sys::ptrace::AUDIT_ARCH_AARCH64.to_ne_bytes());
        info
    }

    pub(super) fn has_fault_address(&self) -> bool {
        let limit = match self.signal() {
            libc::SIGSEGV => linux::NSIGSEGV,
            libc::SIGBUS => linux::NSIGBUS,
            libc::SIGILL => linux::NSIGILL,
            libc::SIGFPE => linux::NSIGFPE,
            libc::SIGTRAP => linux::NSIGTRAP,
            _ => return false,
        };
        self.code() > 0 && (self.code() as u32) <= limit
    }

    pub(super) fn set_fault_address(&mut self, address: u64) {
        self.bytes[FIELDS..FIELDS + 8].copy_from_slice(&address.to_ne_bytes());
    }

    fn signed(&self, offset: usize) -> i32 {
        i32::from_ne_bytes(
            self.bytes[offset..offset + 4]
                .try_into()
                .expect("siginfo field"),
        )
    }

    fn event(signal: i32) -> Self {
        let mut info = Self { bytes: [0; BYTES] };
        info.bytes[SIGNO..SIGNO + 4].copy_from_slice(&signal.to_ne_bytes());
        info
    }
}
