//! DIT 在真实数据故障之前改变，恢复必须采用当前值并保留全部 defined 状态。

use super::*;

pub(super) struct Page {
    address: *mut libc::c_void,
    length: usize,
    pub original: Vec<u8>,
}

impl Page {
    pub(super) fn new() -> Self {
        let length = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(address, libc::MAP_FAILED);
        assert_eq!(address as usize % 32, 0);
        let original: Vec<_> = (0..length).map(|i| ((i * 73) ^ (i >> 3)) as u8).collect();
        unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), address.cast::<u8>(), length) };
        let page = Self {
            address,
            length,
            original,
        };
        assert_eq!(
            unsafe { libc::mprotect(address, length, libc::PROT_NONE) },
            0
        );
        page
    }

    pub(super) fn base(&self) -> u64 {
        self.address as u64
    }

    fn allow(&mut self) -> &mut [u8] {
        assert_eq!(
            unsafe {
                libc::mprotect(
                    self.address,
                    self.length,
                    libc::PROT_READ | libc::PROT_WRITE,
                )
            },
            0
        );
        unsafe { std::slice::from_raw_parts_mut(self.address.cast::<u8>(), self.length) }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.address, self.length) };
    }
}

pub(super) fn memory_pc(code: &Executable, source: u32) -> u64 {
    let recovery = code.decode_recovery().unwrap();
    let points: Vec<_> = recovery
        .state_points()
        .iter()
        .filter(|p| p.memory)
        .collect();
    assert_eq!(points.len(), 1);
    let point = points[0];
    assert_eq!(point.end - point.start, 4);
    let word = u32::from_le_bytes(
        code.code_bytes()[point.start as usize..point.end as usize]
            .try_into()
            .unwrap(),
    );
    assert_eq!(
        word & !(31 << 5),
        source & !(31 << 5),
        "only address Rn may change"
    );
    native_address(code, point.start as usize)
}

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn load_store_faults_keep_changed_dit_and_allow_same_thread_retry() {
    require_dit();
    let _restore = host::RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for initial in [false, true] {
        for (store, source) in [(false, 0xf940_0021), (true, 0xf900_0020)] {
            let mut page = Page::new();
            let mut state = input(initial, OPAQUE[0]);
            state.gpr[1] = 32; // LDR 的目的也是 base，故障原值是 defined。
            let mut expected = state.clone();
            expected.flags ^= DIT;
            expected.pc = PC + 4;
            let name = format!("fault-{initial}-store{store}");
            let code = publish(
                &mut arena,
                &name,
                &[msr_immediate(u32::from(!initial)), source],
            );
            let native_pc = memory_pc(&code, source);
            #[cfg(target_os = "android")]
            let errno = unsafe { libc::__errno() };
            #[cfg(target_os = "linux")]
            let errno = unsafe { libc::__errno_location() };
            unsafe { *errno = libc::ENOENT };
            let result = unsafe { thread.run(&code, &mut state, page.base()) };
            let error = unsafe { *errno };
            record(
                &name,
                &code,
                &format!(
                    "result={result:?} errno={error} expected_native_pc={native_pc:#x}\nframe={state:#?}"
                ),
            );
            let Stop::Fault(fault) = result.unwrap() else {
                panic!("PROT_NONE must fault")
            };
            assert_eq!((fault.signal(), fault.address()), (libc::SIGSEGV, 32));
            assert_eq!(fault.native_pc, Some(native_pc));
            assert_eq!(error, libc::ENOENT);
            assert_frame(&state, &expected);
            assert_eq!(state.window_base, page.base());
            let mut memory = page.original.clone();
            if store {
                memory[32..40].copy_from_slice(&state.gpr[0].to_le_bytes());
            } else {
                expected.gpr[1] = u64::from_le_bytes(memory[32..40].try_into().unwrap());
            }
            let original = page.original.clone();
            assert_eq!(page.allow(), original);
            assert_eq!(
                unsafe { thread.run(&code, &mut state, page.base()) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            expected.pc = PC + 8;
            assert_frame(&state, &expected);
            assert_eq!(page.allow(), memory);
        }
    }
}
