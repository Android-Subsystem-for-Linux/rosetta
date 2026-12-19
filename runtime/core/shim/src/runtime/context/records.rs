//! Linux arm64 sigcontext.h 的记录链；FPSIMD 与 ESR 位于 reserved。
#![forbid(unsafe_code)]

use super::{ContextError, SignalContext};
use crate::recovery::NativeState;
use zerocopy::{
    FromBytes, Immutable, KnownLayout,
    native_endian::{U32, U64},
};

pub(super) const FPSIMD_MAGIC: u32 = 0x4650_8001;
pub(super) const FPSIMD_BYTES: usize = 528;
pub(super) const ESR_MAGIC: u32 = 0x4553_5201;

#[derive(FromBytes, KnownLayout, Immutable)]
#[repr(C)]
struct RecordHeader {
    magic: U32,
    size: U32,
}

#[derive(FromBytes, KnownLayout, Immutable)]
#[repr(C)]
struct FpsimdRecord {
    header: RecordHeader,
    fpsr: U32,
    fpcr: U32,
    vregs: [[u8; 16]; 32],
}

#[derive(FromBytes, KnownLayout, Immutable)]
#[repr(C)]
struct EsrRecord {
    header: RecordHeader,
    esr: U64,
}

const _: () = assert!(std::mem::size_of::<FpsimdRecord>() == FPSIMD_BYTES);

impl SignalContext<'_> {
    pub(super) fn capture_records(
        data: &[u8],
        result: &mut NativeState,
    ) -> Result<(), ContextError> {
        let mut offset = 0usize;
        let mut fpsimd = false;
        loop {
            let (header, _) = data
                .get(offset..)
                .and_then(|rest| RecordHeader::ref_from_prefix(rest).ok())
                .ok_or(ContextError::Record)?;
            let magic = header.magic.get();
            let size = header.size.get() as usize;
            if magic == 0 {
                return if fpsimd {
                    Ok(())
                } else {
                    Err(ContextError::Fpsimd)
                };
            }
            // 尺寸只用于前进到下一条记录；extra、SVE 等记录直接跳过。
            let record = offset
                .checked_add(size)
                .and_then(|end| data.get(offset..end))
                .filter(|_| size >= 16)
                .ok_or(ContextError::Record)?;
            match magic {
                FPSIMD_MAGIC if size == FPSIMD_BYTES => {
                    let rec =
                        FpsimdRecord::ref_from_bytes(record).map_err(|_| ContextError::Record)?;
                    fpsimd = true;
                    result.fpsr = u64::from(rec.fpsr.get());
                    result.fpcr = u64::from(rec.fpcr.get());
                    result.q.copy_from_slice(&rec.vregs);
                }
                ESR_MAGIC => {
                    let (rec, _) =
                        EsrRecord::ref_from_prefix(record).map_err(|_| ContextError::Record)?;
                    result.syndrome = Some(rec.esr.get());
                }
                _ => {}
            }
            offset += size;
        }
    }
}
