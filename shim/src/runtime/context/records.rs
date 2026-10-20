//! Linux arm64 sigcontext.h 的记录链；FPSIMD 与 ESR 必须位于 reserved。
#![forbid(unsafe_code)]

use super::{ContextError, SignalContext};
use crate::recovery::NativeState;

pub(super) const FPSIMD_MAGIC: u32 = 0x4650_8001;
pub(super) const FPSIMD_BYTES: usize = 528;
pub(super) const ESR_MAGIC: u32 = 0x4553_5201;
pub(super) const EXTRA_MAGIC: u32 = 0x4558_5401;

impl SignalContext<'_> {
    pub(super) fn capture_records(
        data: &[u8],
        result: &mut NativeState,
    ) -> Result<(), ContextError> {
        let mut offset = 0usize;
        let mut fpsimd = false;
        let mut esr = false;
        let mut extra = false;
        loop {
            let remaining = &data[offset..];
            // 包含 null header 的槽位也是 16 字节。不能将越界或无终止的链
            // 当作 FPSIMD 已找到后的成功，更不能假定 ESR 在 FPSIMD 以前。
            if remaining.len() < 16 {
                return Err(ContextError::Record);
            }
            let magic = u32::from_ne_bytes(remaining[..4].try_into().expect("record magic"));
            let size =
                u32::from_ne_bytes(remaining[4..8].try_into().expect("record size")) as usize;
            if magic == 0 {
                if size != 0 {
                    return Err(ContextError::Record);
                }
                return if fpsimd {
                    Ok(())
                } else {
                    Err(ContextError::Fpsimd)
                };
            }
            if extra || size < 16 || !size.is_multiple_of(16) || size > remaining.len() {
                return Err(ContextError::Record);
            }
            let record = &remaining[..size];
            match magic {
                FPSIMD_MAGIC => {
                    if fpsimd || size != FPSIMD_BYTES {
                        return Err(ContextError::Record);
                    }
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
                    if esr || size != 16 {
                        return Err(ContextError::Record);
                    }
                    esr = true;
                    result.syndrome =
                        Some(u64::from_ne_bytes(record[8..16].try_into().expect("ESR")));
                }
                EXTRA_MAGIC => {
                    if size < 32 {
                        return Err(ContextError::Record);
                    }
                    // 只检查本地描述符；不读取 datap 指向的扩展区。UAPI 要求
                    // extra 后紧接 null 槽，datap 指向其后首个 16 字节边界。
                    let pointer = u64::from_ne_bytes(record[8..16].try_into().expect("extra ptr"));
                    let bytes = u32::from_ne_bytes(record[16..20].try_into().expect("extra size"));
                    let expected = (data.as_ptr() as u64)
                        .checked_add((offset + size + 16) as u64)
                        .ok_or(ContextError::Record)?;
                    if pointer != expected || bytes < 16 || !bytes.is_multiple_of(16) {
                        return Err(ContextError::Record);
                    }
                    extra = true;
                }
                // SVE/SME 等不属于当前架构现场；仅核对通用边界后跳过。
                // 不能将不理解的有效记录认作损坏，也不能读取它的私有载荷。
                _ => {}
            }
            offset += size;
        }
    }
}
