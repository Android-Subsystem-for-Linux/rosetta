use super::*;

/// 直接查询内核得到的 base/size/flags，不读取生产 Stack 私有状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub base: usize,
    pub size: usize,
    pub flags: i32,
}

impl Snapshot {
    pub fn query() -> Self {
        let mut current: libc::stack_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaltstack(std::ptr::null(), &mut current) },
            0
        );
        Self {
            base: current.ss_sp as usize,
            size: current.ss_size,
            flags: current.ss_flags,
        }
    }

    pub fn install(&self) {
        let value = libc::stack_t {
            ss_sp: self.base as *mut libc::c_void,
            ss_size: self.size,
            ss_flags: self.flags,
        };
        assert_eq!(
            unsafe { libc::sigaltstack(&value, std::ptr::null_mut()) },
            0,
            "{:?}",
            io::Error::last_os_error()
        );
    }

    pub fn disable() -> Self {
        Self {
            base: 0,
            size: 0,
            flags: libc::SS_DISABLE,
        }
        .install();
        let disabled = Self::query();
        assert_eq!(disabled.flags, libc::SS_DISABLE);
        disabled
    }

    pub fn contains(&self, address: usize) -> bool {
        address >= self.base && address < self.base.checked_add(self.size).unwrap()
    }

    pub fn ordinary_thread_stack() -> std::ops::Range<usize> {
        let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
        let mut base: *mut libc::c_void = std::ptr::null_mut();
        let mut size = 0;
        unsafe {
            assert_eq!(libc::pthread_getattr_np(libc::pthread_self(), &mut attr), 0);
            assert_eq!(libc::pthread_attr_getstack(&attr, &mut base, &mut size), 0);
            assert_eq!(libc::pthread_attr_destroy(&mut attr), 0);
        }
        let start = base as usize;
        start..start.checked_add(size).unwrap()
    }

    pub fn assert_guarded(&self) {
        assert_eq!(self.flags & (libc::SS_DISABLE | libc::SS_ONSTACK), 0);
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        assert!(page > 0 && self.base.is_multiple_of(page) && self.size.is_multiple_of(page));
        let minimum =
            (unsafe { libc::getauxval(libc::AT_MINSIGSTKSZ) } as usize).max(libc::MINSIGSTKSZ);
        assert!(self.size >= minimum);
        let end = self.base.checked_add(self.size).unwrap();
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        Self::assert_permissions(
            &maps,
            self.base.checked_sub(page).unwrap(),
            self.base,
            "---p",
        );
        Self::assert_permissions(&maps, self.base, end, "rw-p");
        Self::assert_permissions(&maps, end, end.checked_add(page).unwrap(), "---p");
    }

    fn assert_permissions(maps: &str, start: usize, end: usize, expected: &str) {
        let mut next = start;
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let (left, right) = fields.next().unwrap().split_once('-').unwrap();
            let first = usize::from_str_radix(left, 16).unwrap();
            let last = usize::from_str_radix(right, 16).unwrap();
            let permissions = fields.next().unwrap();
            if first <= next && next < last {
                assert_eq!(permissions, expected, "range {start:#x}..{end:#x}: {line}");
                next = last.min(end);
                if next == end {
                    return;
                }
            }
        }
        panic!("/proc/self/maps left a hole at {next:#x} in {start:#x}..{end:#x}");
    }
}
