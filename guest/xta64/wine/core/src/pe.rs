//! PEB `Ldr` 遍历与 PE32+ / CHPE v2 重定向导出解析（纯 `#![no_std]`，无外部依赖）。

use core::ptr;

const PEB_LDR_OFFSET: usize = 0x18;
const LDR_IN_LOAD_ORDER_LIST_OFFSET: usize = 0x10;
const LDR_ENTRY_DLL_BASE_OFFSET: usize = 0x30;
const LDR_ENTRY_SIZE_OF_IMAGE_OFFSET: usize = 0x40;
const LDR_ENTRY_BASE_DLL_NAME_OFFSET: usize = 0x58;
const MAX_LDR_ENTRIES: usize = 4096;

const PE_OFFSET_FIELD: usize = 0x3c;
const PE32_PLUS_MAGIC: u16 = 0x20b;
const OPT_NUMBER_OF_RVA_AND_SIZES_OFFSET: usize = 0x6c;
const OPT_DATA_DIRECTORY_OFFSET: usize = 0x70;
const LOAD_CONFIG_DATA_DIR_INDEX: usize = 10;
const LOAD_CONFIG_MIN_SIZE_FOR_CHPE: u32 = 0xd0;
const LOAD_CONFIG_CHPE_POINTER_OFFSET: usize = 0xc8;
const CHPE_VERSION_OFFSET: usize = 0x00;
const CHPE_REDIRECTION_RVA_OFFSET: usize = 0x10;
const CHPE_REDIRECTION_COUNT_OFFSET: usize = 0x34;
const CHPE_MIN_HEADER_SIZE: usize = 0x38;

#[inline]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = bytes.get(offset..end)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn pe32plus_data_dir(image: &[u8], index: usize) -> Option<(u32, u32)> {
    if read_u16(image, 0)? != u16::from_le_bytes(*b"MZ") {
        return None;
    }
    let pe = read_u32(image, PE_OFFSET_FIELD)? as usize;
    if read_u32(image, pe)? != u32::from_le_bytes(*b"PE\0\0") {
        return None;
    }
    let opt = pe.checked_add(24)?;
    if read_u16(image, opt)? != PE32_PLUS_MAGIC {
        return None;
    }
    let num_dirs = read_u32(image, opt.checked_add(OPT_NUMBER_OF_RVA_AND_SIZES_OFFSET)?)? as usize;
    if index >= num_dirs {
        return None;
    }
    let dir_off = opt
        .checked_add(OPT_DATA_DIRECTORY_OFFSET)?
        .checked_add(index.checked_mul(8)?)?;
    Some((
        read_u32(image, dir_off)?,
        read_u32(image, dir_off.checked_add(4)?)?,
    ))
}

fn matches_c_str(image: &[u8], rva: usize, target: &[u8]) -> bool {
    let Some(end) = rva.checked_add(target.len()).and_then(|v| v.checked_add(1)) else {
        return false;
    };
    let Some(slice) = image.get(rva..end) else {
        return false;
    };
    slice[..target.len()] == *target && slice[target.len()] == 0
}

/// 在已映射的 PE32+ 内存镜像中按符号名解析导出 RVA（拒绝转发导出）。
pub fn resolve_pe32plus_export_rva(image: &[u8], symbol: &[u8]) -> Option<u32> {
    let (exp_rva, exp_size) = pe32plus_data_dir(image, 0)?;
    if exp_rva == 0 || exp_size < 40 {
        return None;
    }
    let exp = exp_rva as usize;
    let num_funcs = read_u32(image, exp.checked_add(20)?)? as usize;
    let num_names = read_u32(image, exp.checked_add(24)?)? as usize;
    let addr_funcs = read_u32(image, exp.checked_add(28)?)? as usize;
    let addr_names = read_u32(image, exp.checked_add(32)?)? as usize;
    let addr_ords = read_u32(image, exp.checked_add(36)?)? as usize;
    let exp_end = exp_rva.checked_add(exp_size)?;

    for i in 0..num_names {
        let name_rva = read_u32(image, addr_names.checked_add(i.checked_mul(4)?)?)? as usize;
        if !matches_c_str(image, name_rva, symbol) {
            continue;
        }
        let ord = read_u16(image, addr_ords.checked_add(i.checked_mul(2)?)?)? as usize;
        if ord >= num_funcs {
            return None;
        }
        let func_rva = read_u32(image, addr_funcs.checked_add(ord.checked_mul(4)?)?)?;
        if func_rva == 0 || (func_rva >= exp_rva && func_rva < exp_end) {
            return None;
        }
        return ((func_rva as usize) < image.len()).then_some(func_rva);
    }
    None
}

/// 在已映射的 PE32+ 内存镜像中查询 CHPE v2 `RedirectionMetadata` 将 `from_rva` 重定向至原生入口。
pub fn resolve_chpe_v2_redirection(image: &[u8], image_base: u64, from_rva: u32) -> Option<u32> {
    let (lc_rva, _lc_size) = pe32plus_data_dir(image, LOAD_CONFIG_DATA_DIR_INDEX)?;
    if lc_rva == 0 {
        return None;
    }
    let lc = lc_rva as usize;
    let lc_size = read_u32(image, lc)?;
    if lc_size < LOAD_CONFIG_MIN_SIZE_FOR_CHPE {
        return None;
    }
    let chpe_va = read_u64(image, lc.checked_add(LOAD_CONFIG_CHPE_POINTER_OFFSET)?)?;
    let chpe_rva = chpe_va.checked_sub(image_base)? as usize;
    if chpe_rva.checked_add(CHPE_MIN_HEADER_SIZE)? > image.len() {
        return None;
    }
    let version = read_u32(image, chpe_rva.checked_add(CHPE_VERSION_OFFSET)?)?;
    if version < 2 {
        return None;
    }
    let redir_rva = read_u32(image, chpe_rva.checked_add(CHPE_REDIRECTION_RVA_OFFSET)?)? as usize;
    let redir_count =
        read_u32(image, chpe_rva.checked_add(CHPE_REDIRECTION_COUNT_OFFSET)?)? as usize;
    if redir_rva == 0 || redir_count == 0 {
        return None;
    }
    for i in 0..redir_count {
        let entry = redir_rva.checked_add(i.checked_mul(8)?)?;
        let src_rva = read_u32(image, entry)?;
        if src_rva == from_rva {
            let dst_rva = read_u32(image, entry.checked_add(4)?)?;
            return (dst_rva != 0 && (dst_rva as usize) < image.len()).then_some(dst_rva);
        }
    }
    None
}

/// 解析 ARM64EC 进程中目标模块导出符号的真实 ARM64 入口地址。
///
/// 当 `aux_iat_addr` 落在目标模块内时优先对其应用 CHPE v2 重定向；
/// 否则（如 Wine 11.16 未填充 AuxiliaryIAT 而保留 `lld-link` icall thunk）
/// 回退至模块内存导出表 + CHPE v2 `RedirectionMetadata` 解析。
pub fn resolve_arm64ec_export(
    image: &[u8],
    image_base: u64,
    symbol: &[u8],
    aux_iat_addr: u64,
) -> Option<u64> {
    let image_end = image_base.checked_add(image.len() as u64)?;
    if aux_iat_addr >= image_base && aux_iat_addr < image_end {
        let aux_rva = (aux_iat_addr - image_base) as u32;
        let final_rva = resolve_chpe_v2_redirection(image, image_base, aux_rva).unwrap_or(aux_rva);
        return image_base.checked_add(u64::from(final_rva));
    }
    let export_rva = resolve_pe32plus_export_rva(image, symbol)?;
    let final_rva =
        resolve_chpe_v2_redirection(image, image_base, export_rva).unwrap_or(export_rva);
    image_base.checked_add(u64::from(final_rva))
}

/// 遍历 64 位 Windows/Wine `PEB->Ldr->InLoadOrderModuleList` 按小写 ASCII 模块名定位映像基址与大小。
///
/// # Safety
///
/// 调用方须保证 `peb` 为空或指向当前进程有效且稳定的 64 位 `PEB`（如 `ProcessInit` 阶段）。
pub unsafe fn find_loaded_module(
    peb: *const u8,
    ascii_name_lower: &[u8],
) -> Option<(usize, usize)> {
    if peb.is_null() {
        return None;
    }
    // SAFETY: 遵循 64 位 Windows/Wine `PEB` / `PEB_LDR_DATA` / `LDR_DATA_TABLE_ENTRY` 固定偏移布局，
    // 并以 `MAX_LDR_ENTRIES` 限定循环上界防异常链表死循环。
    unsafe {
        let ldr = peb.add(PEB_LDR_OFFSET).cast::<*const u8>().read();
        if ldr.is_null() {
            return None;
        }
        let head = ldr.add(LDR_IN_LOAD_ORDER_LIST_OFFSET);
        let mut link = head.cast::<*const u8>().read();
        for _ in 0..MAX_LDR_ENTRIES {
            if link.is_null() || ptr::eq(link, head) {
                return None;
            }
            let base = link.add(LDR_ENTRY_DLL_BASE_OFFSET).cast::<usize>().read();
            let size = link
                .add(LDR_ENTRY_SIZE_OF_IMAGE_OFFSET)
                .cast::<u32>()
                .read() as usize;
            let name_len = link
                .add(LDR_ENTRY_BASE_DLL_NAME_OFFSET)
                .cast::<u16>()
                .read() as usize;
            let name_buf = link
                .add(LDR_ENTRY_BASE_DLL_NAME_OFFSET + 8)
                .cast::<*const u16>()
                .read();
            if base != 0
                && size != 0
                && !name_buf.is_null()
                && name_len == ascii_name_lower.len() * 2
            {
                let mut matched = true;
                for (i, &expected) in ascii_name_lower.iter().enumerate() {
                    let ch = name_buf.add(i).read();
                    if ch > 0x7f || (ch as u8).to_ascii_lowercase() != expected {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    return Some((base, size));
                }
            }
            link = link.cast::<*const u8>().read();
        }
        None
    }
}
