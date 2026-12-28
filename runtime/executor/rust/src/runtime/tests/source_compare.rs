//! 热源码叶比较与安全冷读取的边界；真实故障只在隔离子进程中执行。
mod fixture;
mod signals;

use super::*;
use fixture::{Memory, Outcome, SyncMask, child, complete, errno_checked, pattern};

#[test]
fn every_byte_mismatch_and_guard_page_tails_preserve_exact_bounds() {
    if child(
        "every_byte_mismatch_and_guard_page_tails_preserve_exact_bounds",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    let _mask = SyncMask::new(false);
    let _execution = ExecutionThread::new().unwrap();
    let memory = Memory::new();
    let end = memory.end();
    assert!(errno_checked(|| unsafe { asm::source_matches(end, &[]) }));
    for length in 1..=129 {
        let offset = memory.page() - length;
        let mut expected = pattern(offset, length);
        let address = memory.base() + offset as u64;
        assert!(errno_checked(|| unsafe {
            asm::source_matches(address, &expected)
        }));
        for byte in 0..length {
            for difference in [0x01, 0x80, 0xff] {
                expected[byte] ^= difference;
                assert!(
                    !errno_checked(|| unsafe { asm::source_matches(address, &expected) }),
                    "length={length} byte={byte} difference={difference:#x}"
                );
                expected[byte] ^= difference;
            }
        }
        assert!(errno_checked(|| unsafe {
            asm::source_matches(address, &expected)
        }));
    }
    assert!(errno_checked(|| unsafe { asm::source_readable(end - 4) }));
    assert!(!errno_checked(|| unsafe { asm::source_readable(end - 3) }));
    eprintln!(
        "source compare: exact equality, every-byte mismatch, lengths 1..129 ending at a real guard, probe4 boundary"
    );
    complete();
}

#[test]
fn three_source_load_widths_and_probe_return_from_real_segv_and_bus() {
    if child(
        "three_source_load_widths_and_probe_return_from_real_segv_and_bus",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    let _mask = SyncMask::new(false);
    signals::reject_forwarded_faults();
    let _execution = ExecutionThread::new().unwrap();
    let memory = Memory::new();
    for length in [16, 4, 1] {
        let expected = vec![0x61; length];
        assert!(!errno_checked(|| unsafe {
            asm::source_matches(memory.end(), &expected)
        }));
    }
    assert!(!errno_checked(|| unsafe {
        asm::source_readable(memory.end())
    }));
    for (length, readable) in [(32, 16), (8, 4), (2, 1)] {
        let mut expected = pattern(memory.page() - readable, readable);
        expected.resize(length, 0x61);
        assert!(!errno_checked(|| unsafe {
            asm::source_matches(memory.end() - readable as u64, &expected)
        }));
    }
    rustix::fs::ftruncate(&memory.fd, 0).unwrap();
    for length in [16, 4, 1] {
        let expected = vec![0x61; length];
        assert!(!errno_checked(|| unsafe {
            asm::source_matches(memory.base(), &expected)
        }));
    }
    assert!(!errno_checked(|| unsafe {
        asm::source_readable(memory.base())
    }));
    eprintln!(
        "source compare: 16/4/1 source faults, late-loop faults and probe4; actual SEGV and truncated-memfd BUS returned with errno intact"
    );
    complete();
}

#[test]
fn eight_byte_source_load_and_late_tail_return_from_real_segv_and_bus() {
    if child(
        "eight_byte_source_load_and_late_tail_return_from_real_segv_and_bus",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    let _mask = SyncMask::new(false);
    signals::reject_forwarded_faults();
    let _execution = ExecutionThread::new().unwrap();
    let memory = Memory::new();
    for readable in [0, 16] {
        let mut expected = pattern(memory.page() - readable, readable);
        expected.resize(readable + 8, 0x61);
        assert!(!errno_checked(|| unsafe {
            asm::source_matches(memory.end() - readable as u64, &expected)
        }));
    }
    rustix::fs::ftruncate(&memory.fd, 0).unwrap();
    assert!(!errno_checked(|| unsafe {
        asm::source_matches(memory.base(), &[0x61; 8])
    }));
    eprintln!("source compare: first and post-16B 8B SEGV, truncated-memfd 8B BUS; errno intact");
    complete();
}

#[test]
fn source_copy_fills_exact_bytes_and_returns_from_real_segv_and_bus() {
    if child(
        "source_copy_fills_exact_bytes_and_returns_from_real_segv_and_bus",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    let _mask = SyncMask::new(false);
    signals::reject_forwarded_faults();
    let _execution = ExecutionThread::new().unwrap();
    let memory = Memory::new();
    for length in [1, 15, 16, 17, 33] {
        let offset = memory.page() - length;
        let mut copied = vec![0; length];
        // SAFETY: The source lies in the live test projection with fault handlers installed.
        assert_eq!(
            errno_checked(|| unsafe {
                asm::source_copy(&mut copied, memory.base() + offset as u64)
            }),
            Ok(())
        );
        assert_eq!(copied, pattern(offset, length), "length={length}");
    }
    // 16 字节循环与单字节尾部各自越过真实保护页。
    for (length, readable) in [(32, 16), (2, 1)] {
        let mut copied = vec![0; length];
        let start = memory.end() - readable as u64;
        // SAFETY: The live test projection has a protected guard page and fault handlers.
        assert_eq!(
            errno_checked(|| unsafe { asm::source_copy(&mut copied, start) }),
            Err(memory.end())
        );
        let replacement = vec![0x42; length];
        // SAFETY: Only this test writes the projection; stores into the guard are recovered.
        assert_eq!(
            errno_checked(|| unsafe { asm::guest_write(start, &replacement) }),
            Err(memory.end())
        );
        // SAFETY: This prefix is within the still-readable portion of the live projection.
        assert_eq!(
            errno_checked(|| unsafe { asm::source_copy(&mut copied[..readable], start) }),
            Ok(())
        );
        assert_eq!(copied[..readable], replacement[..readable]);
    }
    rustix::fs::ftruncate(&memory.fd, 0).unwrap();
    for length in [16, 1] {
        let mut copied = vec![0; length];
        // SAFETY: The live mapping of the truncated memfd delivers a handled synchronous BUS.
        assert_eq!(
            errno_checked(|| unsafe { asm::source_copy(&mut copied, memory.base()) }),
            Err(memory.base())
        );
    }
    eprintln!(
        "source copy: exact tails, 16B/1B SEGV at a guard and truncated-memfd BUS; errno intact"
    );
    complete();
}

#[test]
fn warm_as_compares_actual_private_cow_and_external_shared_alias() {
    if child(
        "warm_as_compares_actual_private_cow_and_external_shared_alias",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    let _mask = SyncMask::new(false);
    let _execution = ExecutionThread::new().unwrap();
    let memory = Memory::new();
    let mut space = memory.space();
    memory.map(&mut space, 0x1000, false);
    memory.map(&mut space, 0x3000, true);
    let original = pattern(0, 16);
    let mut private = original.clone();
    private[0] ^= 0x5a;
    unsafe { space.write_guest_bytes(0x1000, &[private[0]]) };
    for pc in [0x1000, 0x3000] {
        unsafe { space.protect(pc, 4096, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    }
    assert!(unsafe { space.matches_code(0x1000, &private) });
    assert!(unsafe { space.matches_code(0x3000, &original) });
    let mut external = original.clone();
    external[0] ^= 0xa5;
    std::thread::scope(|scope| {
        scope.spawn(|| memory.store(0, external[0])).join().unwrap();
    });
    assert!(unsafe { space.matches_code(0x1000, &private) });
    assert!(!unsafe { space.matches_code(0x3000, &original) });
    assert!(unsafe { space.matches_code(0x3000, &external) });
    assert!(unsafe { space.code_readable(0x3000) });
    assert!(!unsafe { space.matches_code(0x3ffe, &[0; 4]) });
    assert!(!unsafe { space.code_readable(0x3ffe) });
    assert!(!unsafe { space.matches_code(0x3000, &[]) });
    unsafe { space.protect(0x3000, 4096, libc::PROT_READ) }.unwrap();
    assert!(!unsafe { space.matches_code(0x3000, &external) });
    assert!(!unsafe { space.code_readable(0x3000) });
    memory.map(&mut space, 0x3000, true);
    unsafe { space.protect(0x3000, 4096, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    rustix::fs::ftruncate(&memory.fd, 0).unwrap();
    assert!(!errno_checked(|| unsafe {
        space.matches_code(0x3000, &external)
    }));
    assert!(!errno_checked(|| unsafe { space.code_readable(0x3000) }));
    eprintln!(
        "warm AS: private COW, another-thread shared alias, EXEC/complete range and real truncated-backing fault"
    );
    complete();
}

#[test]
fn safe_cold_read_works_without_registration_and_with_sync_signals_blocked() {
    if child(
        "safe_cold_read_works_without_registration_and_with_sync_signals_blocked",
        "run",
        Outcome::Code(73),
    ) {
        return;
    }
    // 此子进程先在无 ExecutionThread 下验证，再在登记 ExecutionThread 但屏蔽同步故障信号时验证。
    let mask = SyncMask::new(true);
    assert!(!crate::runtime::signal::Registration::has_source_fixup());
    let memory = Memory::new();
    let mut space = memory.space();
    memory.map(&mut space, 0x1000, true);
    unsafe { space.protect(0x1000, 4096, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    let expected = pattern(0, 32);
    assert_eq!(space.read_code(0x1000, 32).unwrap(), expected);
    // 即使当前线程已登记 ExecutionThread，只要 SIGSEGV/SIGBUS 处于屏蔽态，
    // 也必须禁用用户态直接解引用 fixup，避免截断 backing 上的同步 SIGBUS 被内核重置为 SIG_DFL。
    let execution = ExecutionThread::new().unwrap();
    assert!(!crate::runtime::signal::Registration::has_source_fixup());
    assert!(space.source_bytes_match(0x1000, &expected));
    assert!(space.is_code_readable(0x1000));
    rustix::fs::ftruncate(&memory.fd, 0).unwrap();
    assert_eq!(
        space.read_code(0x1000, 32).unwrap_err().raw_os_error(),
        Some(libc::EFAULT)
    );
    assert!(!space.source_bytes_match(0x1000, &expected));
    assert!(!space.is_code_readable(0x1000));
    drop(mask);
    assert!(crate::runtime::signal::Registration::has_source_fixup());
    drop(execution);
    assert!(!crate::runtime::signal::Registration::has_source_fixup());
    eprintln!(
        "safe cold PV: unregistered and registered-with-SEGV/BUS-blocked paths both fall back safely on truncated backing"
    );
    complete();
}
