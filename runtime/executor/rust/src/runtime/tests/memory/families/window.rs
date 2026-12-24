//! 首页面为数据，次页面固定保护，末页面只供独立原生指令使用。

pub(super) struct Window {
    pub base: *mut u8,
    pub page: usize,
}

impl Window {
    pub fn new() -> Self {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        assert!(page >= 4096 && page.is_multiple_of(16));
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page * 3,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        let base = base.cast::<u8>();
        assert_eq!(base as usize % page, 0);
        assert_eq!(
            unsafe { libc::mprotect(base.add(page).cast(), page, libc::PROT_NONE) },
            0
        );
        let mut window = Self { base, page };
        window.reset();
        window
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.base, self.page) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.base, self.page) }
    }

    pub fn reset(&mut self) {
        for (index, byte) in self.bytes_mut().iter_mut().enumerate() {
            *byte = ((index * 73) ^ (index >> 3) ^ (index >> 11)) as u8;
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        assert_eq!(unsafe { libc::munmap(self.base.cast(), self.page * 3) }, 0);
    }
}
