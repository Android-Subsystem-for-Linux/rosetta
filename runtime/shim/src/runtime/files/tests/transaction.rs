use super::*;

#[derive(Clone, Copy, Debug)]
enum MalformedBatch {
    ZeroId,
    DuplicateId,
    DuplicateIndex,
    MissingIndex,
    MissingDescriptor,
    ExistingId,
    UnknownBinding,
    DuplicateBinding,
    RemovedBinding,
    UnknownRetired,
    DuplicateRemoved,
    DuplicateRetired,
    LiveRetired,
    ReboundRetired,
    InvalidRemoved,
    InvalidSource,
    ImportedRetired,
    TooManyFiles,
}

impl MalformedBatch {
    const ALL: [Self; 18] = [
        Self::ZeroId,
        Self::DuplicateId,
        Self::DuplicateIndex,
        Self::MissingIndex,
        Self::MissingDescriptor,
        Self::ExistingId,
        Self::UnknownBinding,
        Self::DuplicateBinding,
        Self::RemovedBinding,
        Self::UnknownRetired,
        Self::DuplicateRemoved,
        Self::DuplicateRetired,
        Self::LiveRetired,
        Self::ReboundRetired,
        Self::InvalidRemoved,
        Self::InvalidSource,
        Self::ImportedRetired,
        Self::TooManyFiles,
    ];

    fn apply(self, update: &mut Update, peers: &mut Vec<UnixStream>) {
        match self {
            Self::ZeroId => update.descriptors[0].0 = 0,
            Self::DuplicateId | Self::DuplicateIndex => {
                let (file, peer) = Fixture::channel();
                update.files.push(file);
                peers.push(peer);
                update.descriptors.push(match self {
                    Self::DuplicateId => (2, 1, 0),
                    _ => (3, 0, 0),
                });
            }
            Self::MissingIndex => update.descriptors[0].1 = 1,
            Self::MissingDescriptor => update.descriptors.clear(),
            Self::ExistingId => update.descriptors[0].0 = 1,
            Self::UnknownBinding => update.upsert.push((21, 999)),
            Self::DuplicateBinding => update.upsert.push((20, 1)),
            Self::RemovedBinding => update.removed.push(20),
            Self::UnknownRetired => update.retired.push(999),
            Self::DuplicateRemoved => update.removed.extend([10, 10]),
            Self::DuplicateRetired => update.retired.extend([1, 1]),
            Self::LiveRetired => update.retired.push(1),
            Self::ReboundRetired => {
                update.upsert[0].1 = 1;
                update.removed.push(10);
                update.retired.push(1);
            }
            Self::InvalidRemoved => update.removed.push(i32::MAX as u64 + 1),
            Self::InvalidSource => update.upsert[0].0 = i32::MAX as u64 + 1,
            Self::ImportedRetired => update.retired.push(2),
            Self::TooManyFiles => {
                for id in 3..=66 {
                    let (file, peer) = Fixture::channel();
                    update.descriptors.push((id, update.files.len() as u32, 0));
                    update.files.push(file);
                    peers.push(peer);
                }
            }
        }
    }
}

#[test]
fn malformed_batches_are_atomic_and_release_every_received_fd() {
    for variant in MalformedBatch::ALL {
        let fixture = Fixture::new();
        let (file, peer) = Fixture::channel();
        let mut peers = vec![peer];
        let mut update = Update {
            descriptors: vec![(2, 0, 0)],
            upsert: vec![(20, 2)],
            files: vec![file],
            ..Fixture::update(0)
        };
        variant.apply(&mut update, &mut peers);
        assert!(
            matches!(
                fixture.table.updated(update),
                Err(UpdateError::InvalidUpdate)
            ),
            "variant={variant:?}"
        );
        for peer in peers {
            Fixture::closed(peer);
        }
        fixture.unchanged();
    }
}

#[test]
fn descriptor_indices_determine_contents_and_ids_need_not_arrive_sorted() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .table
            .updated(Update {
                descriptors: vec![(200, 1, 0), (100, 0, 0)],
                upsert: vec![(20, 100), (21, 200)],
                files: vec![Fixture::content(b"first"), Fixture::content(b"second")],
                ..Fixture::update(0)
            })
            .unwrap(),
        1
    );
    Fixture::bytes(&fixture.table.get(20).unwrap(), b"first");
    Fixture::bytes(&fixture.table.get(21).unwrap(), b"second");
    assert_eq!(
        fixture
            .table
            .updated(Update {
                descriptors: vec![(2, 0, 0)],
                upsert: vec![(22, 2)],
                files: vec![Fixture::content(b"later")],
                ..Fixture::update(1)
            })
            .unwrap(),
        2
    );
    Fixture::bytes(&fixture.table.get(22).unwrap(), b"later");
}

#[test]
fn retirement_requires_removing_or_replacing_all_source_associations() {
    let fixture = Fixture::new();
    fixture
        .table
        .updated(Update {
            upsert: vec![(11, 1)],
            ..Fixture::update(0)
        })
        .unwrap();
    let update = Update {
        removed: vec![10],
        retired: vec![1],
        ..Fixture::update(1)
    };
    assert!(matches!(
        fixture.table.updated(update),
        Err(UpdateError::InvalidUpdate)
    ));
    assert!(Arc::ptr_eq(
        &fixture.table.get(10).unwrap(),
        &fixture.table.get(11).unwrap()
    ));
    assert_eq!(
        fixture
            .table
            .updated(Update {
                removed: vec![10, 11],
                retired: vec![1],
                ..Fixture::update(1)
            })
            .unwrap(),
        2
    );
    assert!(fixture.table.get(10).is_err());
    assert!(fixture.table.get(11).is_err());
    Fixture::bytes(&fixture.original, b"seed");
}

#[test]
fn per_delivery_limit_does_not_limit_total_live_resources() {
    let fixture = Fixture::new();
    for revision in 0..2 {
        let mut update = Fixture::update(revision);
        for offset in 0..64 {
            let id = 2 + revision * 64 + offset;
            update.descriptors.push((id, offset as u32, 0));
            update.upsert.push((100 + id, id));
            update.files.push(Fixture::content(&id.to_le_bytes()));
        }
        assert_eq!(fixture.table.updated(update).unwrap(), revision + 1);
    }
    for id in 2u64..130 {
        Fixture::bytes(&fixture.table.get(100 + id).unwrap(), &id.to_le_bytes());
    }
}
