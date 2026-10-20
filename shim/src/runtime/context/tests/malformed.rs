//! 记录尺寸、重复、截断与终止必须检查到整条 reserved 链的结尾。

use super::*;

#[test]
fn fixed_records_reject_wrong_sizes_before_reading_their_payload() {
    for (magic, valid) in [(FPSIMD_MAGIC, FPSIMD_BYTES), (ESR_MAGIC, 16)] {
        for size in [0, 8, 15, 17, 32, 512, 528, 544, 4096, u32::MAX] {
            if size as usize == valid {
                continue;
            }
            let mut input = Fixture::new();
            input.header(0, magic, size);
            assert_eq!(
                input.capture(),
                Err(ContextError::Record),
                "{magic:x}/{size}"
            );
        }
    }
}

#[test]
fn known_record_duplicates_are_rejected_including_zero_esr() {
    let mut input = Fixture::new();
    input.fpsimd();
    input.fpsimd();
    assert_eq!(input.capture(), Err(ContextError::Record));
    for fpsimd_at in 0..3 {
        let mut input = Fixture::new();
        for index in 0..3 {
            if index == fpsimd_at {
                input.fpsimd();
            } else {
                input.esr(0);
            }
        }
        assert_eq!(input.capture(), Err(ContextError::Record));
    }
}

#[test]
fn malformed_tail_after_fpsimd_cannot_escape_validation() {
    for (magic, size) in [(0, 16), (1, 0), (1, 8), (1, 17), (1, u32::MAX)] {
        let mut input = Fixture::new();
        input.fpsimd();
        input.header(input.offset, magic, size);
        assert_eq!(input.capture(), Err(ContextError::Record));
    }
    let mut input = Fixture::new();
    input.fpsimd();
    input.record(0x1122_3344, RECORDS_BYTES - FPSIMD_BYTES);
    assert_eq!(input.capture(), Err(ContextError::Record));
}

#[test]
fn the_last_reserved_slot_can_hold_the_only_terminator() {
    let mut input = Fixture::new();
    input.fpsimd();
    input.esr(0);
    input.record(0x1122_3344, RECORDS_BYTES - FPSIMD_BYTES - 32);
    assert_eq!(input.offset, RECORDS_BYTES - 16);
    assert_eq!(input.capture().unwrap(), input.expected(Some(0)));
}

#[test]
fn terminator_padding_and_bytes_after_it_are_not_parsed_as_more_records() {
    let mut input = Fixture::new();
    input.fpsimd();
    let tail = input.offset + 8;
    input.data()[tail..].fill(0xa5);
    assert_eq!(input.capture().unwrap(), input.expected(None));
}

#[test]
fn truncated_headers_and_records_return_errors_instead_of_partial_contexts() {
    for length in 0..16 {
        let mut state = Fixture::new().expected(None);
        assert_eq!(
            SignalContext::capture_records(&[0; 16][..length], &mut state),
            Err(ContextError::Record)
        );
    }
    let mut input = Fixture::new();
    input.fpsimd();
    input.esr(1);
    let mut state = input.expected(None);
    for length in [16, FPSIMD_BYTES - 1, FPSIMD_BYTES + 8] {
        assert_eq!(
            SignalContext::capture_records(&input.data()[..length], &mut state),
            Err(ContextError::Record)
        );
    }
}
