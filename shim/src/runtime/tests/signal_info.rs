//! 完整 siginfo 保留和 UAPI union 选择；非对称尾部揭示丢字段或越界覆盖。

use super::*;
use crate::runtime::signal::SignalInfo;
use linux_raw_sys::general as linux;

#[test]
fn captured_siginfo_keeps_errno_padding_and_union_except_logical_address() {
    // 从完全初始化的字节储存写 UAPI 字段，不按Rust struct值构造padding。
    let mut raw = Bytes::<128>(core::array::from_fn(|i| (i * 73 + 19) as u8));
    let original = raw.as_mut_ptr().cast::<libc::siginfo_t>();
    unsafe {
        (*original).si_signo = libc::SIGBUS;
        (*original).si_errno = libc::EIO;
        (*original).si_code = libc::BUS_MCEERR_AR;
        let native = raw.as_mut_ptr().cast::<linux::siginfo>();
        (*native)
            .__bindgen_anon_1
            .__bindgen_anon_1
            ._sifields
            ._sigfault
            ._addr = 0x1234_5678usize as *mut libc::c_void;
    }
    let before = raw.0;
    let info = unsafe { SignalInfo::from_kernel(original) };
    assert_eq!(info.bytes(), &before);
    assert_eq!(
        (info.signal(), info.code(), info.errno()),
        (libc::SIGBUS, libc::BUS_MCEERR_AR, libc::EIO)
    );
    assert_eq!(info.address(), 0x1234_5678);
    let rewritten = info.with_fault_address(0xfedc_ba98_7654_3210).unwrap();
    let fields = core::mem::offset_of!(linux::siginfo__bindgen_ty_1__bindgen_ty_1, _sifields);
    for (i, byte) in before.into_iter().enumerate() {
        if (fields..fields + 8).contains(&i) {
            continue;
        }
        assert_eq!(rewritten.bytes()[i], byte, "siginfo byte {i}");
    }
    assert_eq!(rewritten.address(), 0xfedc_ba98_7654_3210);
}

#[test]
fn synthetic_fault_and_syscall_use_distinct_uapi_unions() {
    let fault = Fault::software(libc::SIGILL, linux::ILL_ILLOPC as i32, 0xface_1000);
    assert_eq!(
        (fault.signal(), fault.code(), fault.address()),
        (libc::SIGILL, linux::ILL_ILLOPC as i32, 0xface_1000)
    );
    assert_eq!(
        (fault.info().errno(), fault.native_pc, fault.syndrome),
        (0, None, None)
    );
    let info = SignalInfo::syscall(0x1234_ffff_ffff_fffe, 0x1234_1004);
    let mut bytes = Bytes(*info.bytes());
    let syscall = unsafe { &*bytes.as_mut_ptr().cast::<linux::siginfo>() };
    let syscall = unsafe { syscall.__bindgen_anon_1.__bindgen_anon_1 };
    assert_eq!(
        (syscall.si_signo, syscall.si_errno, syscall.si_code),
        (libc::SIGSYS, 0, linux::SYS_SECCOMP as i32)
    );
    let union = unsafe { syscall._sifields._sigsys };
    assert_eq!(union._call_addr as u64, 0x1234_1004);
    assert_eq!(union._syscall, -2);
    assert_eq!(union._arch, linux_raw_sys::ptrace::AUDIT_ARCH_AARCH64);
    assert!(info.with_fault_address(0x55).is_none());
    let interrupt = Fault::interrupt();
    assert_eq!((interrupt.signal(), interrupt.code()), (libc::SIGCHLD, 0));
    assert!(interrupt.info().with_fault_address(0x55).is_none());
}

#[test]
fn kernel_or_unknown_codes_are_not_rewritten_as_fault_addresses() {
    for code in [0, -1, linux::SI_KERNEL as i32, i32::MAX] {
        let mut bytes = Bytes([0x37u8; 128]);
        let original = bytes.as_mut_ptr().cast::<libc::siginfo_t>();
        unsafe {
            (*original).si_signo = libc::SIGSEGV;
            (*original).si_errno = 0;
            (*original).si_code = code;
        }
        let captured = unsafe { SignalInfo::from_kernel(original) };
        assert_eq!(captured.bytes(), &bytes.0);
        assert!(captured.with_fault_address(0x55).is_none());
    }
}
