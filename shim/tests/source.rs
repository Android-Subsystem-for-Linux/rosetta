use shim::source::{Isa, Source, SourceError};
use std::sync::Arc;

fn bytes(value: &[u8]) -> Arc<[u8]> {
    value.into()
}

#[test]
fn segments_preserve_real_addresses_and_do_not_fill_holes() {
    let source = Source::from_segments(
        Isa::A64,
        vec![(0x1000, bytes(&[1; 8])), (0x3000, bytes(&[2; 4]))],
    )
    .unwrap();
    assert_eq!(
        (source.start(), source.end(), source.byte_len()),
        (0x1000, 0x3004, 12)
    );
    assert_eq!(source.bytes_at(0x1004), Some([1u8; 4].as_slice()));
    assert_eq!(source.bytes_at(0x3000), Some([2u8; 4].as_slice()));
    for pc in [0xfff, 0x1008, 0x1fff, 0x2000, 0x2fff, 0x3004] {
        assert!(source.bytes_at(pc).is_none(), "hole/end {pc:x}");
    }
}

#[test]
fn adjacent_segments_have_the_same_identity_as_one_contiguous_input() {
    let segmented = Source::from_segments(
        Isa::A64,
        vec![(0x1000, bytes(&[1; 4])), (0x1004, bytes(&[2; 4]))],
    )
    .unwrap();
    let joined = Source::new(Isa::A64, 0x1000, [&[1u8; 4][..], &[2u8; 4]].concat()).unwrap();
    assert_eq!(segmented, joined);
    assert_eq!(segmented.segments().len(), 1);
}

#[test]
fn malformed_sources_fail_at_construction() {
    for (isa, segments, error) in [
        (Isa::A64, vec![], SourceError::Empty),
        (Isa::A64, vec![(0x1000, bytes(&[]))], SourceError::Empty),
        (
            Isa::A64,
            vec![(0x1001, bytes(&[0; 4]))],
            SourceError::Alignment,
        ),
        (
            Isa::A64,
            vec![(0x1000, bytes(&[0; 3]))],
            SourceError::Alignment,
        ),
        (
            Isa::X64,
            vec![(u64::MAX, bytes(&[0]))],
            SourceError::Overflow,
        ),
        (
            Isa::A64,
            vec![(0x1000, bytes(&[0; 8])), (0x1004, bytes(&[0; 4]))],
            SourceError::Order,
        ),
        (
            Isa::A64,
            vec![(0x3000, bytes(&[0; 4])), (0x1000, bytes(&[0; 4]))],
            SourceError::Order,
        ),
    ] {
        assert_eq!(Source::from_segments(isa, segments), Err(error));
    }
    assert!(Source::new(Isa::X64, 0x1001, &[1u8, 2, 3][..]).is_ok());
}
