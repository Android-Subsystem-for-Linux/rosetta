use super::*;

pub(super) type Row = (Range<u64>, u64, i32, i32, Option<(u64, u64)>);

impl Fixture {
    pub(super) fn protocol_capacity() -> u64 {
        6 * Self::host_page()
    }

    pub(super) fn protocol_space(table: Arc<Table>) -> AddressSpace {
        let cap = Self::protocol_capacity();
        AddressSpace::new(cap as usize, STUB..STUB + cap, table).unwrap()
    }

    pub(super) fn protocol_file(host_pages: usize, mode: rustix::fs::OFlags) -> OwnedFd {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let h = Self::host_page() as usize;
        let path = std::env::temp_dir().join(format!(
            "shim-protocol-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        for page in 0..host_pages {
            writer.write_all(&vec![page as u8 + 1; h]).unwrap();
        }
        let file = rustix::fs::open(
            &path,
            mode | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        std::fs::remove_file(path).unwrap();
        file
    }

    /// 读取公开映射事实，不读取/复制Ledger的私有protocol判定。
    pub(super) fn protocol_rows(space: &AddressSpace) -> Vec<Row> {
        space
            .mappings()
            .unwrap()
            .map(|row| {
                (
                    row.range,
                    row.offset,
                    row.protection,
                    row.flags,
                    row.resource.map(|resource| resource.identity()),
                )
            })
            .collect()
    }

    pub(super) fn protocol_fill_page(address: u64, seed: u8) -> Vec<u8> {
        assert!(
            Self::permissions(address)
                .as_deref()
                .is_some_and(|permissions| permissions.starts_with("rw"))
        );
        let h = Self::host_page();
        let expected: Vec<_> = (0..h)
            .map(|index| seed.wrapping_add((index as u8).wrapping_mul(17)) ^ (index >> 8) as u8)
            .collect();
        for (index, &value) in expected.iter().enumerate() {
            Self::store(address + index as u64, value);
        }
        expected
    }

    pub(super) fn protocol_page(address: u64, expected: &[u8], permissions: &str) {
        assert_eq!(expected.len(), Self::host_page() as usize);
        // 先核权限，回归若把页reset为PROT_NONE则正常断言失败，不去裸读。
        assert_eq!(Self::permissions(address).as_deref(), Some(permissions));
        for (index, &value) in expected.iter().enumerate() {
            assert_eq!(
                Self::byte(address + index as u64),
                value,
                "page={address:#x} offset={index}"
            );
        }
    }
}
