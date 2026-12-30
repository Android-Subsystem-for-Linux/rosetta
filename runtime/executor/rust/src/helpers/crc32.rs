//! SSE4.2 CRC32C（Castagnoli 多项式 0x82f6_3b78）纯 Rust 冷路径回退（无原生 A64 CRC32 设备）。
use super::HelperContext;
use crate::state::Frame;

const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82f6_3b78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

pub(crate) fn crc32c(mut crc: u32, value: u64, bytes: usize) -> u32 {
    for byte in value.to_le_bytes().into_iter().take(bytes.min(8)) {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// `ctx.scratch[0]` = 源值，`ctx.scratch[1]` = `crc32_init | (bytes << 32)`；结果写回 `ctx.scratch[0]`。
pub(super) extern "C" fn helper_crc32(_frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let value = ctx.scratch[0];
    let crc = ctx.scratch[1] as u32;
    let bytes = ((ctx.scratch[1] >> 32) as usize).min(8);
    ctx.scratch[0] = u64::from(crc32c(crc, value, bytes));
    0
}
