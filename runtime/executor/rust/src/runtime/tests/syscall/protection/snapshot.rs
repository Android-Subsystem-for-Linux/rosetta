//! 只在发布前、dispatch 独占 payload 的时段或 join 后读取，绝不跨 native 写持引用。
use super::*;
use crate::runtime::memory::AddressSpace;
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    range: Range<u64>,
    offset: u64,
    protection: i32,
    flags: i32,
    identity: Option<(u64, u64)>,
}

struct Page {
    logical: u64,
    host: u64,
    permissions: [u8; 4],
    bytes: [u8; PAGE as usize],
}

pub(super) struct Snapshot {
    mappings: Vec<Entry>,
    pages: Vec<Page>,
}

impl Snapshot {
    pub fn take(space: &AddressSpace) -> Self {
        for (address, protection) in [
            (STUB, libc::PROT_READ),
            (STUB + ALIGN, libc::PROT_READ | libc::PROT_WRITE),
        ] {
            let mapping = space.mapping(address).unwrap().unwrap();
            assert_eq!(mapping.protection, protection);
            assert_eq!(mapping.offset, address - STUB);
            assert_eq!(mapping.flags & libc::MAP_SHARED, libc::MAP_SHARED);
        }
        let native = std::fs::read_to_string("/proc/self/maps").unwrap();
        let mut mappings = Vec::new();
        let mut pages = Vec::new();
        for mapping in space.mappings().unwrap() {
            for logical in (mapping.range.start..mapping.range.end).step_by(PAGE as usize) {
                let host = space.host_address(logical, PAGE).unwrap();
                let permissions = Self::permissions(&native, host);
                let expected = [
                    b'r',
                    if mapping.protection & libc::PROT_WRITE != 0 {
                        b'w'
                    } else {
                        b'-'
                    },
                    b'-',
                    if mapping.flags & libc::MAP_SHARED != 0 {
                        b's'
                    } else {
                        b'p'
                    },
                ];
                assert_eq!(
                    permissions, expected,
                    "actual kernel permission at {logical:#x}"
                );
                let bytes = unsafe { (host as *const [u8; PAGE as usize]).read_volatile() };
                if logical == GUARD {
                    assert!(bytes.iter().all(|byte| *byte == GUARD_BYTE));
                }
                pages.push(Page {
                    logical,
                    host,
                    permissions,
                    bytes,
                });
            }
            mappings.push(Entry {
                range: mapping.range,
                offset: mapping.offset,
                protection: mapping.protection,
                flags: mapping.flags,
                identity: mapping.resource.map(|resource| resource.identity()),
            });
        }
        Self { mappings, pages }
    }

    pub fn assert_unchanged(self, space: &AddressSpace) {
        let after = Self::take(space);
        assert_eq!(
            after.mappings, self.mappings,
            "all mapping ownership/offsets/permissions"
        );
        assert_eq!(after.pages.len(), self.pages.len());
        for (before, after) in self.pages.into_iter().zip(after.pages) {
            assert_eq!(
                (before.logical, before.host, before.permissions),
                (after.logical, after.host, after.permissions)
            );
            // 不在失败日志打印整页，避免阻塞隔离 child 的 stderr pipe。
            assert!(
                before.bytes == after.bytes,
                "full page changed at {:#x}",
                before.logical
            );
        }
    }

    fn permissions(maps: &str, address: u64) -> [u8; 4] {
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let (start, end) = fields.next().unwrap().split_once('-').unwrap();
            let start = u64::from_str_radix(start, 16).unwrap();
            let end = u64::from_str_radix(end, 16).unwrap();
            if address >= start && address + PAGE <= end {
                return fields.next().unwrap().as_bytes().try_into().unwrap();
            }
        }
        panic!("native protocol/guest page absent at {address:#x}");
    }
}
