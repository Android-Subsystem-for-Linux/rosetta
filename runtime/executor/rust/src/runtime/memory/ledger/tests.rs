use super::*;
use std::{io::Read, os::unix::net::UnixStream};

mod boundaries;
mod coalesce;
mod edits;
mod model;
mod protocol;
mod resources;

struct Fixture;

impl Fixture {
    fn entry(end: u64, offset: u64) -> Entry {
        Entry {
            end,
            offset,
            protection: 3,
            protocol: false,
            flags: 0x12,
            private_dirty: false,
            resource: None,
        }
    }

    fn resource() -> Arc<FileResource> {
        let (file, _) = UnixStream::pair().unwrap();
        crate::runtime::files::Table::seeded(10, 1, Arc::new(file.into()))
            .unwrap()
            .get(10)
            .unwrap()
    }

    fn rows(ledger: &Ledger) -> Vec<(u64, u64, u64, i32, i32)> {
        ledger
            .iter()
            .map(|(start, entry)| {
                (
                    start,
                    entry.end,
                    entry.offset,
                    entry.protection,
                    entry.flags,
                )
            })
            .collect()
    }

    fn same_resource(ledger: &Ledger, address: u64, resource: &Arc<FileResource>) {
        let (_, entry) = ledger.get(address).unwrap();
        assert!(Arc::ptr_eq(entry.resource.as_ref().unwrap(), resource));
    }

    fn invariant(ledger: &Ledger) {
        let mut previous_end = 0;
        for (start, entry) in ledger.iter() {
            assert!(previous_end <= start && start < entry.end);
            assert!(entry.offset.checked_add(entry.end - start).is_some());
            previous_end = entry.end;
        }
    }
}
