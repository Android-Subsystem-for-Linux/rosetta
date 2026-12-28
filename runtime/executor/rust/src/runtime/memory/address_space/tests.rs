use super::*;
use crate::runtime::files::Update;
use std::{
    fs::File,
    io::Write,
    os::fd::{AsRawFd, OwnedFd},
    sync::atomic::{AtomicU64, Ordering},
};

mod files;
mod permissions;
mod projection;
mod protocol;
mod source;
mod subpage;
mod watch;

const PAGE: u64 = 4096;
const CAPACITY: u64 = 8 * PAGE;
const STUB: u64 = 1 << 47;
const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;
const PRIVATE: i32 = libc::MAP_FIXED | libc::MAP_PRIVATE;
const SHARED: i32 = libc::MAP_FIXED | libc::MAP_SHARED;

struct Fixture;

impl Fixture {
    fn host_page() -> u64 {
        rustix::param::page_size() as u64
    }

    fn space(table: Arc<Table>) -> AddressSpace {
        let stub_bytes = 2 * Self::host_page();
        AddressSpace::new(CAPACITY as usize, STUB..STUB + stub_bytes, table).unwrap()
    }

    fn empty() -> AddressSpace {
        Self::space(Arc::new(Table::default()))
    }

    fn opened(pages: usize, modes: &[rustix::fs::OFlags]) -> Vec<OwnedFd> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "shim-address-space-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        for page in 0..pages {
            writer
                .write_all(&vec![page as u8 + 1; PAGE as usize])
                .unwrap();
        }
        let result: Result<Vec<_>, _> = modes
            .iter()
            .map(|mode| {
                rustix::fs::open(
                    &path,
                    *mode | rustix::fs::OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                )
            })
            .collect();
        std::fs::remove_file(path).unwrap();
        result.unwrap()
    }

    fn table(file: OwnedFd) -> Arc<Table> {
        Arc::new(Table::seeded(10, 1, Arc::new(file)).unwrap())
    }

    fn arguments(start: u64, length: u64, protection: i32, flags: i32, offset: u64) -> [u64; 6] {
        [start, length, protection as u64, flags as u64, 10, offset]
    }

    fn anonymous(space: &mut AddressSpace, start: u64, length: u64, protection: i32) {
        let flags = PRIVATE | libc::MAP_ANONYMOUS;
        assert_eq!(
            unsafe { space.map(Self::arguments(start, length, protection, flags, 0)) }.unwrap(),
            start
        );
    }

    fn byte(address: u64) -> u8 {
        // 调用点只读取已确认可读的真实映射，不跨映射操作保留 Rust 引用。
        unsafe { std::ptr::read_volatile(address as *const u8) }
    }

    fn store(address: u64, value: u8) {
        // 调用点只写入已确认可写的真实映射。
        unsafe { std::ptr::write_volatile(address as *mut u8, value) }
    }

    fn permissions(address: u64) -> Option<String> {
        std::fs::read_to_string("/proc/self/maps")
            .unwrap()
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let (lo, hi) = fields.next().unwrap().split_once('-').unwrap();
                let lo = u64::from_str_radix(lo, 16).unwrap();
                let hi = u64::from_str_radix(hi, 16).unwrap();
                let permissions = fields.next().unwrap();
                (lo <= address && address < hi).then(|| permissions.to_owned())
            })
    }

    /// 跨 4 KiB / 16 KiB 宿主统一读取 guest 页的有效宿主权限：
    /// - 4 KiB 宿主或 16 KiB `Uniform`/`M1` 直映（`PTE == 0`）：直接核对 `/proc/self/maps`；
    /// - 16 KiB `M2` 别名槽：核对别名槽原生无执行位（`x == '-'`）且结合平坦 PTE 的 `EFF_R`/`EFF_W` 报告有效权限。
    fn guest_permissions(space: &AddressSpace, guest_addr: u64) -> Option<String> {
        let base = space.window_base().unwrap();
        let Some(pte) = space.pte_for(guest_addr) else {
            return Self::permissions(base + guest_addr);
        };
        if pte == 0 {
            return Self::permissions(base + guest_addr);
        }
        if pte & crate::soft_mmu::PTE_MAPPED == 0 {
            return Some("---p".to_owned());
        }
        let host_va = space.guest_host_va(guest_addr);
        let kernel = Self::permissions(host_va)?;
        let bytes = kernel.as_bytes();
        assert_eq!(
            bytes[2], b'-',
            "native alias slot must strip EXEC: {kernel}"
        );
        let r = if pte & crate::soft_mmu::PTE_EFF_R != 0 {
            b'r'
        } else {
            b'-'
        };
        let w = if pte & crate::soft_mmu::PTE_EFF_W != 0 {
            b'w'
        } else {
            b'-'
        };
        Some(String::from_utf8(vec![r, w, b'-', bytes[3]]).unwrap())
    }

    fn entries(space: &AddressSpace) -> Vec<(Range<u64>, u64, i32)> {
        space
            .mappings()
            .unwrap()
            .map(|mapping| (mapping.range, mapping.offset, mapping.protection))
            .collect()
    }

    fn errno<T>(result: Result<T, MappingError>, expected: i32) {
        let error = result.err().unwrap();
        assert!(matches!(error, MappingError::System(_)), "{error}");
        assert_eq!(error.original().raw_os_error(), Some(expected));
    }

    fn retired(table: &Table) {
        assert_eq!(
            table
                .updated(Update {
                    base_revision: 0,
                    revision: 1,
                    descriptors: vec![],
                    upsert: vec![],
                    removed: vec![10],
                    retired: vec![1],
                    files: vec![],
                })
                .unwrap(),
            1
        );
    }
}
