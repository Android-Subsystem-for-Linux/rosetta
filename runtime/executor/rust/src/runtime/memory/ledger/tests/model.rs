use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ByteMapping {
    offset: u64,
    protection: i32,
    flags: i32,
    resource: usize,
}

#[test]
fn pointwise_oracle_checks_mixed_edits_after_every_operation() {
    const CAPACITY: usize = 47;
    let resources = [Fixture::resource(), Fixture::resource()];
    let mut ledger = Ledger::new();
    let mut expected = [None; CAPACITY];
    let mut random = 0x18c5_u64;
    for step in 0..600 {
        // 确定性输入覆盖碎片和跨洞编辑；独立按字节定义结果，不复刻分段算法。
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let a = (random >> 32) as usize % (CAPACITY + 1);
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let b = (random >> 32) as usize % (CAPACITY + 1);
        let start = a.min(b);
        let end = a.max(b);
        let protection = (step % 8) as i32;
        match step % 3 {
            0 if start != end => {
                let resource = step % resources.len();
                let offset = (step * 101) as u64;
                let flags = (step % 17) as i32;
                ledger
                    .replace(
                        start as u64,
                        Entry {
                            end: end as u64,
                            offset,
                            protection,
                            protocol: false,
                            flags,
                            private_dirty: false,
                            resource: Some(resources[resource].clone()),
                        },
                    )
                    .unwrap();
                for (index, byte) in expected.iter_mut().enumerate().take(end).skip(start) {
                    *byte = Some(ByteMapping {
                        offset: offset + (index - start) as u64,
                        protection,
                        flags,
                        resource,
                    });
                }
            }
            1 => {
                ledger.remove(start as u64..end as u64).unwrap();
                expected[start..end].fill(None);
            }
            _ => {
                ledger
                    .protect(start as u64..end as u64, protection)
                    .unwrap();
                for byte in expected[start..end].iter_mut().flatten() {
                    byte.protection = protection;
                }
            }
        }
        Fixture::invariant(&ledger);
        for (address, expected) in expected.iter().enumerate() {
            let actual = ledger.get(address as u64).map(|(start, entry)| {
                let resource = resources
                    .iter()
                    .position(|resource| Arc::ptr_eq(entry.resource.as_ref().unwrap(), resource))
                    .unwrap();
                ByteMapping {
                    offset: entry.offset + address as u64 - start,
                    protection: entry.protection,
                    flags: entry.flags,
                    resource,
                }
            });
            assert_eq!(
                actual.as_ref(),
                expected.as_ref(),
                "step {step}, byte {address}"
            );
        }
        assert!(ledger.get(CAPACITY as u64).is_none());
        let mut previous = None;
        let mut segments = 0;
        for &byte in &expected {
            if let Some(current) = byte {
                let continuation = previous.map(|previous: ByteMapping| ByteMapping {
                    offset: previous.offset + 1,
                    ..previous
                });
                if continuation != Some(current) {
                    segments += 1;
                }
            }
            previous = byte;
        }
        assert_eq!(
            ledger.iter().count(),
            segments,
            "fragmentation at step {step}"
        );
    }
}
