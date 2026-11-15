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
mod recovery;
mod source;
mod watch;

const PAGE: u64 = 4096;
const CAPACITY: u64 = 6 * PAGE;
const STUB: u64 = 1 << 47;
const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;
const PRIVATE: i32 = libc::MAP_FIXED | libc::MAP_PRIVATE;
const SHARED: i32 = libc::MAP_FIXED | libc::MAP_SHARED;

struct Fixture;

impl Fixture {
    fn space(table: Arc<Table>) -> AddressSpace {
        AddressSpace::new(CAPACITY as usize, STUB..STUB + 2 * PAGE, table).unwrap()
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
