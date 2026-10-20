//! extra 仅检查本地描述符；不读取其指针，不从外区补取 FPSIMD 或 ESR。

use super::*;

impl Fixture {
    fn extra(&mut self, bytes: usize) {
        let pointer = self.data().as_ptr() as u64 + (self.offset + bytes + 16) as u64;
        let record = self.record(EXTRA_MAGIC, bytes);
        record[8..16].copy_from_slice(&pointer.to_ne_bytes());
        record[16..20].copy_from_slice(&16u32.to_ne_bytes());
    }
}

#[test]
fn valid_extra_is_not_followed_even_when_it_points_outside_reserved() {
    let mut input = Fixture::new();
    input.fpsimd();
    input.record(0x1122_3344, RECORDS_BYTES - FPSIMD_BYTES - 48);
    input.extra(32);
    assert_eq!(input.offset, RECORDS_BYTES - 16);
    assert_eq!(input.capture().unwrap(), input.expected(None));
    let mut input = Fixture::new();
    input.extra(32);
    assert_eq!(input.capture(), Err(ContextError::Fpsimd));
}

#[test]
fn extra_must_be_followed_immediately_by_the_null_terminator() {
    for magic in [FPSIMD_MAGIC, ESR_MAGIC, EXTRA_MAGIC, 0x1122_3344] {
        let mut input = Fixture::new();
        input.fpsimd();
        input.extra(32);
        input.header(input.offset, magic, 16);
        assert_eq!(input.capture(), Err(ContextError::Record));
    }
}

#[test]
fn extra_rejects_wrong_size_pointer_and_external_region_length() {
    for size in [16, 24, 4096] {
        let mut input = Fixture::new();
        input.fpsimd();
        input.header(input.offset, EXTRA_MAGIC, size);
        assert_eq!(input.capture(), Err(ContextError::Record));
    }
    for (pointer_delta, bytes) in [(1u64, 16u32), (16, 16), (0, 0), (0, 8), (0, 17)] {
        let mut input = Fixture::new();
        input.fpsimd();
        let offset = input.offset;
        input.extra(32);
        let record = &mut input.data()[offset..offset + 32];
        let pointer = u64::from_ne_bytes(record[8..16].try_into().unwrap());
        record[8..16].copy_from_slice(&(pointer + pointer_delta).to_ne_bytes());
        record[16..20].copy_from_slice(&bytes.to_ne_bytes());
        assert_eq!(input.capture(), Err(ContextError::Record));
    }
}

#[test]
fn extended_extra_descriptor_keeps_its_reported_size_and_local_terminator() {
    let mut input = Fixture::new();
    input.fpsimd();
    input.esr(0);
    input.extra(48);
    assert_eq!(input.capture().unwrap(), input.expected(Some(0)));
}
