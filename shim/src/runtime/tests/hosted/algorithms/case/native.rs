//! 原生同字节固定映射与标准BLR/RET跳板；不经过Compiler生成参考结果。

use super::*;

pub(super) struct NativeCode {
    address: u64,
}

impl NativeCode {
    pub(super) fn new(file: &File, offset: u64, address: u64) -> Self {
        let mapped = unsafe {
            libc::mmap(
                address as *mut libc::c_void,
                4096,
                RX,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                offset as libc::off_t,
            )
        };
        assert_ne!(mapped, libc::MAP_FAILED);
        let result = Self {
            address: mapped as u64,
        };
        assert_eq!(result.address, address, "fixed native CODE is unavailable");
        unsafe {
            crate::runtime::asm::publish(mapped.cast(), mapped.cast(), 4096);
        }
        result
    }

    pub(super) unsafe fn call(&self, data: u64, nodes: usize, repeats: usize, stack: u64) -> u64 {
        unsafe extern "C" {
            fn shim_bench_call_stack(
                function: u64,
                data: u64,
                count: usize,
                repeats: usize,
                stack: u64,
            ) -> u64;
        }
        unsafe { shim_bench_call_stack(self.address, data, nodes, repeats, stack) }
    }
}

impl Drop for NativeCode {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::munmap(self.address as *mut libc::c_void, 4096) },
            0
        );
    }
}
