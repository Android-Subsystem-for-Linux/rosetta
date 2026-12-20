use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Byte {
    offset: u64,
    protection: i32,
    protocol: bool,
}

#[test]
fn mixed_protocol_and_mapping_edits_match_an_independent_byte_model() {
    const CAPACITY: usize = 48;
    let mut ledger = Ledger::new();
    let mut expected = [None::<Byte>; CAPACITY];
    let mut random = 0x4218_bc90_1735_u64;
    for step in 0..512 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let a = (random >> 32) as usize % (CAPACITY + 1);
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let b = (random >> 32) as usize % (CAPACITY + 1);
        let (start, end) = (a.min(b), a.max(b));
        let range = start as u64..end as u64;
        match step % 4 {
            0 if start != end => {
                ledger
                    .replace(start as u64, Fixture::entry(end as u64, step * 101))
                    .unwrap();
                for (index, byte) in expected.iter_mut().enumerate().take(end).skip(start) {
                    *byte = Some(Byte {
                        offset: step * 101 + (index - start) as u64,
                        protection: 3,
                        protocol: false,
                    });
                }
            }
            1 => {
                let protection = (step % 7) as i32;
                ledger.protect(range, protection).unwrap();
                for byte in expected[start..end].iter_mut().flatten() {
                    byte.protection = protection;
                }
            }
            2 => {
                ledger.remove(range).unwrap();
                expected[start..end].fill(None);
            }
            3 => {
                ledger.pin_protocol(range).unwrap();
                for byte in expected[start..end].iter_mut().flatten() {
                    byte.protocol = true;
                }
            }
            _ => (),
        }
        Fixture::invariant(&ledger);
        let mut segments = 0;
        for (address, byte) in expected.iter().enumerate() {
            let actual = ledger.get(address as u64).map(|(start, entry)| Byte {
                offset: entry.offset + address as u64 - start,
                protection: entry.protection,
                protocol: entry.protocol,
            });
            assert_eq!(actual, *byte, "step={step} address={address}");
            if let Some(byte) = byte {
                let adjacent = address > 0
                    && expected[address - 1].is_some_and(|left| {
                        left.offset + 1 == byte.offset
                            && left.protection == byte.protection
                            && left.protocol == byte.protocol
                    });
                segments += usize::from(!adjacent);
            }
        }
        assert_eq!(
            ledger.iter().count(),
            segments,
            "step={step} canonical segments"
        );
        for lo in 0..=CAPACITY {
            let hi = (lo + 5).min(CAPACITY);
            assert_eq!(
                ledger.protocol_overlaps(lo as u64..hi as u64),
                expected[lo..hi].iter().flatten().any(|byte| byte.protocol)
            );
        }
    }
}
