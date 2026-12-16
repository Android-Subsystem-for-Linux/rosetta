//! ELF64 (AArch64 little-endian) 解释器与 RPATH 就地修补，替代宿主 `patchelf`。
//!
//! 链接期保留只读槽位 `xta64_interp_slot` 并写入 `-Wl,-rpath,<dir>`（生成
//! `DT_RUNPATH`）。本模块在文件原位完成两件事，不移动或新增任何 `PT_LOAD` 段：
//! 1. 把客体动态链接器路径写入只读段内的 `xta64_interp_slot`，并更新 `PT_INTERP` 与 `.interp`；
//! 2. 将 `PT_DYNAMIC` 中的 `DT_RUNPATH` 改为 `DT_RPATH`，使 Box64 的 `dlopen` 继承该搜索路径。

use anyhow::{Context, Result, bail, ensure};

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PF_W: u32 = 2;
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;
const DT_STRSZ: i64 = 10;
const DT_RPATH: i64 = 15;
const DT_RUNPATH: i64 = 29;

const INTERP_SLOT_SIZE: usize = 256;
const INTERP_SLOT_MAGIC: &[u8; 20] = b"ASL_XTA64_INTERP_V1\0";

#[derive(Clone, Copy)]
struct LoadSegment {
    offset: usize,
    vaddr: u64,
    paddr: u64,
    filesz: usize,
    writable: bool,
}

#[derive(Clone, Copy)]
struct SectionTable {
    offset: usize,
    entsize: usize,
    num: usize,
    strndx: usize,
}

#[derive(Clone, Copy)]
struct InterpSlot {
    offset: usize,
    vaddr: u64,
    paddr: u64,
}

/// 就地更新 ELF64 字节流的 `PT_INTERP` 与 `DT_RPATH`，并验证零 `libc++.so` 依赖。
pub fn patch_bytes_and_audit(data: &mut [u8], interpreter: &str) -> Result<()> {
    let interp_bytes = interpreter.as_bytes();
    ensure!(
        !interp_bytes.is_empty() && !interp_bytes.contains(&0),
        "非法 ELF 解释器路径: {interpreter:?}"
    );
    let new_filesz = interp_bytes.len() + 1;
    ensure!(
        new_filesz <= INTERP_SLOT_SIZE,
        "ELF 解释器路径长度 {new_filesz} 超出槽位上限 {INTERP_SLOT_SIZE}"
    );
    ensure!(
        data.len() >= 64
            && &data[0..4] == ELF_MAGIC
            && data[4] == ELFCLASS64
            && data[5] == ELFDATA2LSB,
        "目标文件不是 64 位小端 ELF"
    );

    let (interp_phdr, dynamic_range, loads) = parse_program_headers(data)?;
    let slot = find_interp_slot(data, &loads)?;

    data[slot.offset..slot.offset + INTERP_SLOT_SIZE].fill(0);
    data[slot.offset..slot.offset + interp_bytes.len()].copy_from_slice(interp_bytes);

    write_u64(data, checked_offset(interp_phdr, 8)?, slot.offset as u64)?;
    write_u64(data, checked_offset(interp_phdr, 16)?, slot.vaddr)?;
    write_u64(data, checked_offset(interp_phdr, 24)?, slot.paddr)?;
    write_u64(data, checked_offset(interp_phdr, 32)?, new_filesz as u64)?;
    write_u64(data, checked_offset(interp_phdr, 40)?, new_filesz as u64)?;

    let sections = SectionTable {
        offset: usize::try_from(read_u64(data, 40)?).context("e_shoff 溢出")?,
        entsize: read_u16(data, 58)? as usize,
        num: read_u16(data, 60)? as usize,
        strndx: read_u16(data, 62)? as usize,
    };
    if sections.offset != 0
        && sections.num > 0
        && sections.strndx < sections.num
        && sections.entsize >= 64
    {
        update_interp_section(data, sections, slot, new_filesz as u64)?;
    }

    let (dyn_off, dyn_size) = dynamic_range;
    patch_and_audit_dynamic(data, dyn_off, dyn_size, &loads)
}

fn parse_program_headers(data: &[u8]) -> Result<(usize, (usize, usize), Vec<LoadSegment>)> {
    let e_phoff = usize::try_from(read_u64(data, 32)?).context("e_phoff 溢出")?;
    let e_phentsize = read_u16(data, 54)? as usize;
    let e_phnum = read_u16(data, 56)? as usize;
    ensure!(
        e_phentsize >= 56,
        "异常 ELF64 program header 尺寸: {e_phentsize}"
    );

    let mut interp_phdr = None;
    let mut dynamic_range = None;
    let mut loads = Vec::new();
    for i in 0..e_phnum {
        let base = i
            .checked_mul(e_phentsize)
            .and_then(|off| e_phoff.checked_add(off))
            .context("program header 偏移溢出")?;
        let p_type = read_u32(data, base)?;
        let p_flags = read_u32(data, checked_offset(base, 4)?)?;
        let p_offset =
            usize::try_from(read_u64(data, checked_offset(base, 8)?)?).context("p_offset 溢出")?;
        let p_vaddr = read_u64(data, checked_offset(base, 16)?)?;
        let p_paddr = read_u64(data, checked_offset(base, 24)?)?;
        let p_filesz =
            usize::try_from(read_u64(data, checked_offset(base, 32)?)?).context("p_filesz 溢出")?;
        match p_type {
            PT_INTERP => interp_phdr = Some(base),
            PT_DYNAMIC => dynamic_range = Some((p_offset, p_filesz)),
            PT_LOAD => loads.push(LoadSegment {
                offset: p_offset,
                vaddr: p_vaddr,
                paddr: p_paddr,
                filesz: p_filesz,
                writable: (p_flags & PF_W) != 0,
            }),
            _ => {}
        }
    }
    Ok((
        interp_phdr.context("ELF 缺少 PT_INTERP 段")?,
        dynamic_range.context("ELF 缺少 PT_DYNAMIC 段")?,
        loads,
    ))
}

fn find_interp_slot(data: &[u8], loads: &[LoadSegment]) -> Result<InterpSlot> {
    let mut found = None;
    for seg in loads.iter().filter(|seg| !seg.writable) {
        let end = seg
            .offset
            .checked_add(seg.filesz)
            .filter(|&end| end <= data.len())
            .context("PT_LOAD 文件范围越界")?;
        let slice = &data[seg.offset..end];
        let mut cursor = 0;
        while let Some(rel) = find_subslice(&slice[cursor..], INTERP_SLOT_MAGIC) {
            let pos = cursor + rel;
            let file_off = seg
                .offset
                .checked_add(pos)
                .context("xta64_interp_slot 文件偏移溢出")?;
            ensure!(
                file_off
                    .checked_add(INTERP_SLOT_SIZE)
                    .is_some_and(|slot_end| slot_end <= end),
                "xta64_interp_slot 超出所属只读段范围"
            );
            let delta = pos as u64;
            ensure!(found.is_none(), "ELF 中发现多个 xta64_interp_slot 标记");
            found = Some(InterpSlot {
                offset: file_off,
                vaddr: seg
                    .vaddr
                    .checked_add(delta)
                    .context("xta64_interp_slot 虚拟地址溢出")?,
                paddr: seg
                    .paddr
                    .checked_add(delta)
                    .context("xta64_interp_slot 物理地址溢出")?,
            });
            cursor = pos + INTERP_SLOT_MAGIC.len();
        }
    }
    found.context("ELF 只读段中未找到 xta64_interp_slot 标记")
}

fn section_header_offset(sections: SectionTable, index: usize) -> Result<usize> {
    index
        .checked_mul(sections.entsize)
        .and_then(|off| sections.offset.checked_add(off))
        .context("section header 偏移溢出")
}

fn update_interp_section(
    data: &mut [u8],
    sections: SectionTable,
    slot: InterpSlot,
    size: u64,
) -> Result<()> {
    let shstr_hdr = section_header_offset(sections, sections.strndx)?;
    let shstr_off = usize::try_from(read_u64(data, checked_offset(shstr_hdr, 24)?)?)
        .context(".shstrtab 偏移溢出")?;
    let shstr_size = usize::try_from(read_u64(data, checked_offset(shstr_hdr, 32)?)?)
        .context(".shstrtab 尺寸溢出")?;
    let shstr_end = shstr_off
        .checked_add(shstr_size)
        .filter(|&end| end <= data.len())
        .context(".shstrtab 越界")?;

    for i in 0..sections.num {
        let sh = section_header_offset(sections, i)?;
        let name_off = read_u32(data, sh)? as usize;
        if name_off >= shstr_size {
            continue;
        }
        let tail = &data[shstr_off + name_off..shstr_end];
        if tail.starts_with(b".interp\0") {
            write_u64(data, checked_offset(sh, 16)?, slot.vaddr)?;
            write_u64(data, checked_offset(sh, 24)?, slot.offset as u64)?;
            write_u64(data, checked_offset(sh, 32)?, size)?;
            break;
        }
    }
    Ok(())
}

fn patch_and_audit_dynamic(
    data: &mut [u8],
    dyn_off: usize,
    dyn_size: usize,
    loads: &[LoadSegment],
) -> Result<()> {
    let end = dyn_off
        .checked_add(dyn_size)
        .filter(|&end| end <= data.len())
        .context("PT_DYNAMIC 范围越界")?;
    let mut has_rpath = false;
    let mut strtab_vaddr = None;
    let mut strsz = None;
    let mut needed = Vec::new();
    let mut off = dyn_off;
    while let Some(next) = off.checked_add(16).filter(|&next| next <= end) {
        let tag = i64::from_le_bytes(data[off..off + 8].try_into()?);
        if tag == DT_NULL {
            break;
        }
        let val_off = off + 8;
        match tag {
            DT_RUNPATH => {
                data[off..val_off].copy_from_slice(&DT_RPATH.to_le_bytes());
                has_rpath = true;
            }
            DT_RPATH => has_rpath = true,
            DT_STRTAB => strtab_vaddr = Some(read_u64(data, val_off)?),
            DT_STRSZ => {
                strsz = Some(usize::try_from(read_u64(data, val_off)?).context("DT_STRSZ 溢出")?);
            }
            DT_NEEDED => {
                needed
                    .push(usize::try_from(read_u64(data, val_off)?).context("DT_NEEDED 偏移溢出")?);
            }
            _ => {}
        }
        off = next;
    }
    if !has_rpath {
        bail!("PT_DYNAMIC 中缺少 DT_RUNPATH/DT_RPATH 条目");
    }
    if needed.is_empty() {
        return Ok(());
    }
    let strtab_vaddr = strtab_vaddr.context("PT_DYNAMIC 含 DT_NEEDED 但缺少 DT_STRTAB")?;
    let (strtab_off, seg_end) = loads
        .iter()
        .find_map(|seg| {
            let delta = strtab_vaddr.checked_sub(seg.vaddr)?;
            let delta_usize = usize::try_from(delta).ok()?;
            if delta_usize >= seg.filesz {
                return None;
            }
            let off = seg.offset.checked_add(delta_usize)?;
            let seg_end = seg.offset.checked_add(seg.filesz)?;
            (seg_end <= data.len() && off < seg_end).then_some((off, seg_end))
        })
        .context("无法映射 DT_STRTAB 虚拟地址到文件偏移")?;
    let strtab_end = if let Some(sz) = strsz {
        strtab_off
            .checked_add(sz)
            .filter(|&e| e <= seg_end)
            .context("DT_STRTAB 范围越界")?
    } else {
        seg_end
    };
    let strtab = &data[strtab_off..strtab_end];
    for idx in needed {
        let tail = strtab.get(idx..).context("DT_NEEDED 字符串偏移越界")?;
        let nul = tail
            .iter()
            .position(|&b| b == 0)
            .context("DT_NEEDED 字符串缺少 NUL 终止符")?;
        let lib = std::str::from_utf8(&tail[..nul]).context("DT_NEEDED 含非 UTF-8 字节")?;
        ensure!(
            !lib.starts_with("libc++.so") && !lib.starts_with("libc++abi.so"),
            "xta64 loader 禁止动态依赖 C++ 运行库: {lib}"
        );
    }
    Ok(())
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn checked_offset(base: usize, delta: usize) -> Result<usize> {
    base.checked_add(delta).context("ELF 偏移溢出")
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    let end = checked_offset(offset, 2)?;
    let slice = data.get(offset..end).context("ELF 读取 u16 越界")?;
    Ok(u16::from_le_bytes(slice.try_into()?))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let end = checked_offset(offset, 4)?;
    let slice = data.get(offset..end).context("ELF 读取 u32 越界")?;
    Ok(u32::from_le_bytes(slice.try_into()?))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64> {
    let end = checked_offset(offset, 8)?;
    let slice = data.get(offset..end).context("ELF 读取 u64 越界")?;
    Ok(u64::from_le_bytes(slice.try_into()?))
}

fn write_u64(data: &mut [u8], offset: usize, value: u64) -> Result<()> {
    let end = checked_offset(offset, 8)?;
    let slice = data.get_mut(offset..end).context("ELF 写入 u64 越界")?;
    slice.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_interp_and_promotes_runpath_to_rpath() {
        let mut elf = vec![0u8; 4096];
        elf[0..4].copy_from_slice(ELF_MAGIC);
        elf[4] = ELFCLASS64;
        elf[5] = ELFDATA2LSB;
        // e_phoff = 64, e_phentsize = 56, e_phnum = 3
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&3u16.to_le_bytes());

        // phdr 0: PT_INTERP
        let p0 = 64;
        elf[p0..p0 + 4].copy_from_slice(&PT_INTERP.to_le_bytes());
        // phdr 1: PT_LOAD (PF_R = 4) covering file 0x200..0x600 at vaddr 0x1000200
        let p1 = p0 + 56;
        elf[p1..p1 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        elf[p1 + 4..p1 + 8].copy_from_slice(&4u32.to_le_bytes());
        elf[p1 + 8..p1 + 16].copy_from_slice(&0x200u64.to_le_bytes());
        elf[p1 + 16..p1 + 24].copy_from_slice(&0x1000200u64.to_le_bytes());
        elf[p1 + 24..p1 + 32].copy_from_slice(&0x1000200u64.to_le_bytes());
        elf[p1 + 32..p1 + 40].copy_from_slice(&0x400u64.to_le_bytes());
        // phdr 2: PT_DYNAMIC at 0x700 (32 bytes)
        let p2 = p1 + 56;
        elf[p2..p2 + 4].copy_from_slice(&PT_DYNAMIC.to_le_bytes());
        elf[p2 + 8..p2 + 16].copy_from_slice(&0x700u64.to_le_bytes());
        elf[p2 + 32..p2 + 40].copy_from_slice(&32u64.to_le_bytes());

        // Slot at 0x280 inside RO PT_LOAD
        elf[0x280..0x280 + INTERP_SLOT_MAGIC.len()].copy_from_slice(INTERP_SLOT_MAGIC);
        // Dynamic entry: DT_RUNPATH = 0x42, followed by DT_NULL
        elf[0x700..0x708].copy_from_slice(&DT_RUNPATH.to_le_bytes());
        elf[0x708..0x710].copy_from_slice(&0x42u64.to_le_bytes());

        let target = "/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1";
        patch_bytes_and_audit(&mut elf, target).unwrap();

        assert_eq!(read_u64(&elf, p0 + 8).unwrap(), 0x280);
        assert_eq!(read_u64(&elf, p0 + 16).unwrap(), 0x1000280);
        assert_eq!(read_u64(&elf, p0 + 32).unwrap(), (target.len() + 1) as u64);
        assert_eq!(&elf[0x280..0x280 + target.len()], target.as_bytes());
        assert_eq!(elf[0x280 + target.len()], 0);
        assert_eq!(
            i64::from_le_bytes(elf[0x700..0x708].try_into().unwrap()),
            DT_RPATH
        );
    }

    fn build_synthetic_elf(dynamic_entries: &[(i64, u64)], strtab_bytes: &[u8]) -> Vec<u8> {
        let mut elf = vec![0u8; 4096];
        elf[0..4].copy_from_slice(ELF_MAGIC);
        elf[4] = ELFCLASS64;
        elf[5] = ELFDATA2LSB;
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&3u16.to_le_bytes());

        let p0 = 64;
        elf[p0..p0 + 4].copy_from_slice(&PT_INTERP.to_le_bytes());

        // RO PT_LOAD covering file 0x200..0x600 at vaddr 0x1000200 (slot at 0x280, strtab at 0x400)
        let p1 = p0 + 56;
        elf[p1..p1 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        elf[p1 + 4..p1 + 8].copy_from_slice(&4u32.to_le_bytes());
        elf[p1 + 8..p1 + 16].copy_from_slice(&0x200u64.to_le_bytes());
        elf[p1 + 16..p1 + 24].copy_from_slice(&0x1000200u64.to_le_bytes());
        elf[p1 + 24..p1 + 32].copy_from_slice(&0x1000200u64.to_le_bytes());
        elf[p1 + 32..p1 + 40].copy_from_slice(&0x400u64.to_le_bytes());

        let dyn_size = ((dynamic_entries.len() + 1) * 16) as u64;
        let p2 = p1 + 56;
        elf[p2..p2 + 4].copy_from_slice(&PT_DYNAMIC.to_le_bytes());
        elf[p2 + 8..p2 + 16].copy_from_slice(&0x700u64.to_le_bytes());
        elf[p2 + 32..p2 + 40].copy_from_slice(&dyn_size.to_le_bytes());

        elf[0x280..0x280 + INTERP_SLOT_MAGIC.len()].copy_from_slice(INTERP_SLOT_MAGIC);
        elf[0x400..0x400 + strtab_bytes.len()].copy_from_slice(strtab_bytes);

        for (i, &(tag, val)) in dynamic_entries.iter().enumerate() {
            let off = 0x700 + i * 16;
            elf[off..off + 8].copy_from_slice(&tag.to_le_bytes());
            elf[off + 8..off + 16].copy_from_slice(&val.to_le_bytes());
        }
        elf
    }

    #[test]
    fn rejects_needed_without_strtab_and_libcxx_and_strsz_overflow() {
        let target = "/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1";

        let mut missing_strtab = build_synthetic_elf(&[(DT_RUNPATH, 0), (DT_NEEDED, 1)], b"");
        assert!(patch_bytes_and_audit(&mut missing_strtab, target).is_err());

        let strtab = b"\0libc.so.6\0libc++.so.1\0";
        let mut ok_elf = build_synthetic_elf(
            &[
                (DT_RUNPATH, 0),
                (DT_STRTAB, 0x1000400),
                (DT_STRSZ, strtab.len() as u64),
                (DT_NEEDED, 1),
            ],
            strtab,
        );
        patch_bytes_and_audit(&mut ok_elf, target).unwrap();

        let mut bad_lib = build_synthetic_elf(
            &[
                (DT_RUNPATH, 0),
                (DT_STRTAB, 0x1000400),
                (DT_STRSZ, strtab.len() as u64),
                (DT_NEEDED, 11),
            ],
            strtab,
        );
        assert!(patch_bytes_and_audit(&mut bad_lib, target).is_err());

        let mut oob_strsz = build_synthetic_elf(
            &[
                (DT_RUNPATH, 0),
                (DT_STRTAB, 0x1000400),
                (DT_STRSZ, 0x500),
                (DT_NEEDED, 1),
            ],
            strtab,
        );
        assert!(patch_bytes_and_audit(&mut oob_strsz, target).is_err());
    }
}
