use super::*;

pub(super) type Row = (Range<u64>, u64, i32, i32, Option<(u64, u64)>);

impl Fixture {
    pub(super) fn protocol_space(table: Arc<Table>) -> AddressSpace {
        AddressSpace::new(CAPACITY as usize, STUB..STUB + CAPACITY, table).unwrap()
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
        let expected: Vec<_> = (0..PAGE)
            .map(|index| seed.wrapping_add((index as u8).wrapping_mul(17)) ^ (index >> 8) as u8)
            .collect();
        for (index, &value) in expected.iter().enumerate() {
            Self::store(address + index as u64, value);
        }
        expected
    }

    pub(super) fn protocol_page(address: u64, expected: &[u8], permissions: &str) {
        assert_eq!(expected.len(), PAGE as usize);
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
