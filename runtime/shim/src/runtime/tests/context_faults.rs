//! 真实数据访问错误保留内核 ESR；本测试不声称完成 guest ESR 转换或取指故障。

use super::*;
pub(super) mod native;

fn mapping_at(address: u64) -> io::Result<Option<String>> {
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    Ok(maps.lines().find(|line| {
        let Some(range) = line.split_whitespace().next() else { return false; };
        let Some((start, end)) = range.split_once('-') else { return false; };
        matches!((u64::from_str_radix(start, 16), u64::from_str_radix(end, 16)), (Ok(start), Ok(end)) if start <= address && address < end)
    }).map(str::to_owned))
}

// 位定义来自 Linux arch/arm64/include/asm/esr.h；gVisor 的
// pkg/hostarch/hostarch_arm64.go::ESRAccessType 同样使用 EC、WnR 和 CM。
// https://github.com/torvalds/linux/blob/master/arch/arm64/include/asm/esr.h
// signal.c::setup_sigframe 将 thread.fault_code 写入真实 ESR_MAGIC 记录，
// 本测试通过 Fault.syndrome 读取该记录，不从 si_code 合成。
// https://github.com/torvalds/linux/blob/master/arch/arm64/kernel/signal.c
const EC_SHIFT: u32 = 26;
const EC_DABT_LOW: u64 = 0x24;
const IL: u64 = 1 << 25;
const WNR: u64 = 1 << 6;
const CM: u64 = 1 << 8;
const S1PTW: u64 = 1 << 7;
const FNV: u64 = 1 << 10;
const FSC: u64 = 0x3f;
const FSC_TYPE: u64 = 0x3c;
const FSC_TRANSLATION: u64 = 0x04;
const FSC_PERMISSION: u64 = 0x0c;

#[test]
fn real_load_store_faults_retain_native_esr_and_allow_same_thread_retry() {
    // SAFETY: sysconf has no pointer arguments or memory preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    // SAFETY: mmap creates a new anonymous page with no existing Rust aliases.
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(mapping, libc::MAP_FAILED);
    assert_eq!(mapping as usize % page, 0);
    let original: Vec<_> = (0..page).map(|i| ((i * 73) ^ (i >> 3)) as u8).collect();
    let mut thread = ExecutionThread::new().unwrap();
    for (store, source, native_word) in [
        (false, 0xf940_0021u32, 0xf861_6b61u32),
        (true, 0xf900_0020, 0xf821_6b60),
    ] {
        let (code, native_pc) = checked_access(source, native_word);
        // SAFETY: The owned page is writable and disjoint from original's Vec.
        unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), mapping.cast::<u8>(), page) };
        // SAFETY: The whole page is owned and no guest execution is active.
        assert_eq!(unsafe { libc::mprotect(mapping, page, libc::PROT_NONE) }, 0);
        let mut before = frame(Isa::A64);
        before.gpr[1] = 32;
        before.pc = 0x1000;
        before.flags = 0xb000_0000;
        before.fpcr = 0x0040_0000;
        before.fpsr = 0x0800_0000;
        // SAFETY: The page remains reserved; this serial test owns execution and
        // the process-wide native oracle for the complete comparison.
        let mut comparison =
            unsafe { Comparison::observe(&mut thread, &code, &before, mapping, store) };
        comparison.record(mapping as u64, source, native_word, native_pc);
        comparison.verify(&before, mapping as u64, native_pc, store);
        // SAFETY: The same owned mapping and execution thread remain live; comparison
        // has completed and no other reader or oracle accesses this page.
        unsafe {
            retry(
                &mut thread,
                &code,
                mapping,
                &original,
                before,
                &mut comparison.first,
                store,
            )
        };
    }
    // SAFETY: Both guest execution and native observation have stopped using the page.
    assert_eq!(unsafe { libc::munmap(mapping, page) }, 0);
}

fn checked_access(source: u32, expected: u32) -> (Arc<Executable>, u64) {
    // LDR X1,[X1] keeps its base as the destination, whose value is defined on abort.
    let code = executable(Isa::A64, &source.to_le_bytes());
    let recovery = code.decode_recovery().unwrap();
    let memory: Vec<_> = recovery
        .state_points()
        .iter()
        .filter(|point| point.memory)
        .collect();
    assert_eq!(memory.len(), 1);
    let point = memory[0];
    assert_eq!(point.end - point.start, 4);
    let word = u32::from_le_bytes(
        code.code_bytes()[point.start as usize..point.end as usize]
            .try_into()
            .unwrap(),
    );
    assert_eq!(word, expected, "one register-offset access");
    let pc = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + u64::from(point.start);
    (code, pc)
}

struct Comparison {
    first: Frame,
    fault: Fault,
    first_errno: i32,
    native: io::Result<native::Observation>,
    second: Frame,
    second_result: io::Result<Stop>,
    second_errno: i32,
    protected_map: io::Result<Option<String>>,
    after_map: io::Result<Option<String>>,
    far_map: io::Result<Option<String>>,
}

impl Comparison {
    unsafe fn observe(
        thread: &mut ExecutionThread,
        code: &Executable,
        before: &Frame,
        mapping: *mut libc::c_void,
        store: bool,
    ) -> Self {
        #[cfg(target_os = "android")]
        // SAFETY: Bionic returns this thread's live errno slot.
        let errno = unsafe { libc::__errno() };
        #[cfg(target_os = "linux")]
        // SAFETY: libc returns this thread's live errno slot.
        let errno = unsafe { libc::__errno_location() };
        // SAFETY: The caller retains a page containing the full eight-byte access.
        let address = unsafe { mapping.cast::<u8>().add(32) };
        let protected_map = mapping_at(address as u64);
        let mut first = before.clone();
        // SAFETY: The current thread owns errno and the protected guest window.
        unsafe { *errno = libc::ENOENT };
        // SAFETY: The caller retains the aligned window and finite generated snippet.
        let Stop::Fault(fault) = unsafe { thread.run(code, &mut first, mapping as u64) }.unwrap()
        else {
            panic!("PROT_NONE access must fault")
        };
        // SAFETY: The thread-local errno pointer remains live.
        let first_errno = unsafe { *errno };
        let access = if store {
            native::Access::Store
        } else {
            native::Access::Load
        };
        // SAFETY: The caller owns the protected page; guest execution has stopped
        // and this serial test is the only process-wide oracle caller.
        let native = unsafe { native::reference(access, address, before.gpr[0]) };
        let mut second = before.clone();
        // SAFETY: The thread owns its live errno slot.
        unsafe { *errno = libc::ENOENT };
        // SAFETY: The same protected mapping and finite snippet remain live.
        let second_result = unsafe { thread.run(code, &mut second, mapping as u64) };
        // SAFETY: The thread-local errno pointer remains live.
        let second_errno = unsafe { *errno };
        let after_map = mapping_at(address as u64);
        let far_map = mapping_at(first.window_base.wrapping_add(fault.address()));
        Self {
            first,
            fault,
            first_errno,
            native,
            second,
            second_result,
            second_errno,
            protected_map,
            after_map,
            far_map,
        }
    }

    fn record(&self, base: u64, source: u32, native_word: u32, native_pc: u64) {
        let reported_far = self.first.window_base.wrapping_add(self.fault.address());
        let report = format!(
            "order=DBT1,native,DBT2\nDBT1={:?} errno={}\nnative={:?}\nDBT2={:?} errno={}\ninput_b={base:#x} first_frame_b={:#x} second_frame_b={:#x} native_far_reconstructed={reported_far:#x} expected_native_pc={native_pc:#x} source_word={source:08x} native_word={native_word:08x} map_before={:?} map_after={:?} map_of_reported_far={:?}\n",
            self.fault,
            self.first_errno,
            self.native,
            self.second_result,
            self.second_errno,
            self.first.window_base,
            self.second.window_base,
            self.protected_map,
            self.after_map,
            self.far_map
        );
        eprint!("{report}");
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(
                directory.join(format!("native-data-abort-{source:08x}.esr")),
                report,
            )
            .unwrap();
        }
    }

    fn verify(&self, before: &Frame, base: u64, native_pc: u64, store: bool) {
        let protected = self
            .protected_map
            .as_ref()
            .unwrap()
            .as_ref()
            .expect("target must have a VMA before DBT access");
        assert_eq!(protected.split_whitespace().nth(1), Some("---p"));
        assert_eq!(
            self.after_map.as_ref().unwrap().as_deref(),
            Some(protected.as_str())
        );
        assert_eq!(
            self.far_map.as_ref().unwrap().as_deref(),
            Some(protected.as_str())
        );
        let native = self
            .native
            .as_ref()
            .expect("same-thread native control must return its kernel packet");
        assert_eq!(native.pc, native.expected_pc);
        assert_eq!((native.base, native.address), (base + 32, base + 32));
        let native_esr = native
            .syndrome
            .expect("native control must have actual kernel ESR");
        let Stop::Fault(second_fault) = self.second_result.as_ref().unwrap() else {
            panic!("second DBT access must fault")
        };
        for (fault, frame, error) in [
            (&self.fault, &self.first, self.first_errno),
            (second_fault, &self.second, self.second_errno),
        ] {
            assert_eq!(error, libc::ENOENT);
            assert_eq!(frame.window_base, base);
            architecture_eq(frame, before);
            assert_eq!((fault.signal(), fault.address()), (libc::SIGSEGV, 32));
            assert_eq!(fault.native_pc, Some(native_pc));
            assert_eq!(
                (
                    fault.signal(),
                    fault.code(),
                    frame.window_base.wrapping_add(fault.address())
                ),
                (native.signal, native.code, native.address)
            );
            check_esr(fault, native_esr, store);
        }
    }
}

fn architecture_eq(actual: &Frame, expected: &Frame) {
    assert_eq!(
        (
            actual.gpr,
            actual.sp,
            actual.pc,
            actual.flags,
            actual.tls,
            actual.q,
            actual.fpcr,
            actual.fpsr,
        ),
        (
            expected.gpr,
            expected.sp,
            expected.pc,
            expected.flags,
            expected.tls,
            expected.q,
            expected.fpcr,
            expected.fpsr,
        ),
    );
}

fn check_esr(fault: &Fault, native: u64, store: bool) {
    let esr = fault
        .syndrome
        .expect("native data abort must carry the kernel ESR record");
    let classified_bits = 0xfc00_0000 | IL | WNR | CM | S1PTW | FNV | FSC;
    assert_eq!(esr & classified_bits, native & classified_bits);
    assert_eq!((esr >> EC_SHIFT) & 0x3f, EC_DABT_LOW);
    assert_ne!(esr & IL, 0, "A64 instruction length is 32 bits");
    assert_eq!(esr & WNR != 0, store);
    assert_eq!(esr & (CM | S1PTW | FNV), 0);
    // 不固定页表层级，不读取 ISV=0 时无效的 SAS/SRT 字段。
    assert!(
        matches!((esr & FSC) & FSC_TYPE, FSC_TRANSLATION | FSC_PERMISSION),
        "unexpected native DFSC {:#x}",
        esr & FSC
    );
}

unsafe fn retry(
    thread: &mut ExecutionThread,
    code: &Executable,
    mapping: *mut libc::c_void,
    original: &[u8],
    mut expected: Frame,
    state: &mut Frame,
    store: bool,
) {
    // SAFETY: The caller owns the complete page, with no guest or native oracle active.
    assert_eq!(
        unsafe { libc::mprotect(mapping, original.len(), libc::PROT_READ | libc::PROT_WRITE) },
        0
    );
    // SAFETY: The page is readable again and no execution mutates it during this comparison.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(mapping.cast::<u8>(), original.len()) },
        original
    );
    let mut memory = original.to_vec();
    expected.pc = 0x1004;
    if store {
        memory[32..40].copy_from_slice(&expected.gpr[0].to_le_bytes());
    } else {
        expected.gpr[1] = u64::from_le_bytes(original[32..40].try_into().unwrap());
    }
    // SAFETY: The same live aligned window is writable; the snippet terminates.
    assert_eq!(
        unsafe { thread.run(code, state, mapping as u64) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    architecture_eq(state, &expected);
    // SAFETY: Execution has stopped and the caller still owns the complete page.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(mapping.cast::<u8>(), original.len()) },
        memory
    );
}
