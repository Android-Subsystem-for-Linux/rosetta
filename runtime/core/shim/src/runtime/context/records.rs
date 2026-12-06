//! Linux arm64 sigcontext.h 的记录链；FPSIMD 与 ESR 位于 reserved。
#![forbid(unsafe_code)]

use super::{ContextError, SignalContext};
use crate::recovery::NativeState;

pub(super) const FPSIMD_MAGIC: u32 = 0x4650_8001;
pub(super) const FPSIMD_BYTES: usize = 528;
pub(super) const ESR_MAGIC: u32 = 0x4553_5201;

impl SignalContext<'_> {
    pub(super) fn capture_records(
        data: &[u8],
        result: &mut NativeState,
    ) -> Result<(), ContextError> {
        let mut offset = 0usize;
        let mut fpsimd = false;
        loop {
            let header = data.get(offset..offset + 8).ok_or(ContextError::Record)?;
            let magic = u32::from_ne_bytes(header[..4].try_into().expect("record magic"));
            let size = u32::from_ne_bytes(header[4..].try_into().expect("record size")) as usize;
            if magic == 0 {
                return if fpsimd {
                    Ok(())
                } else {
                    Err(ContextError::Fpsimd)
                };
            }
            // 尺寸只用于前进到下一条记录；extra、SVE 等记录直接跳过。
            let record = data
                .get(offset..offset + size)
                .filter(|_| size >= 16)
                .ok_or(ContextError::Record)?;
            match magic {
                FPSIMD_MAGIC if size == FPSIMD_BYTES => {
                    fpsimd = true;
                    result.fpsr =
                        u64::from(u32::from_ne_bytes(record[8..12].try_into().expect("FPSR")));
                    result.fpcr =
                        u64::from(u32::from_ne_bytes(record[12..16].try_into().expect("FPCR")));
                    for (index, q) in result.q.iter_mut().enumerate() {
                        q.copy_from_slice(&record[16 + index * 16..32 + index * 16]);
                    }
                }
                ESR_MAGIC => {
                    result.syndrome =
                        Some(u64::from_ne_bytes(record[8..16].try_into().expect("ESR")));
                }
                _ => {}
            }
            offset += size;
        }
    }
}
