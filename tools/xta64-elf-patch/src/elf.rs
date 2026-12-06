//! ELF64 (AArch64 little-endian) 解释器与 RPATH 就地修补，替代宿主 `patchelf`。
//!
//! 链接期由 `zig cc` 保留只读槽位 `xta64_interp_slot` 并写入 `-Wl,-rpath,<dir>`（生成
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
const INTERP_SLOT_MAGIC: &[u8; 24] = b"ROSETTA_XTA64_INTERP_V1\0";

#[derive(Clone, Copy)]
struct LoadSegment {
    offset: usize,
    vaddr: u64,
    paddr: u64,
    filesz: usize,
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
    patch_bytes(data, interpreter)?;
    verify_no_libcxx(data)
}

fn verify_no_libcxx(data: &[u8]) -> Result<()> {
    let e_phoff = read_u64(data, 32)? as usize;
    let e_phentsize = read_u16(data, 54)? as usize;
    let e_phnum = read_u16(data, 56)? as usize;

    let mut loads = Vec::new();
    let mut dynamic = None;
    for i in 0..e_phnum {
        let base = e_phoff + i * e_phentsize;
        let p_type = read_u32(data, base)?;
        let p_offset = read_u64(data, base + 8)? as usize;
        let p_vaddr = read_u64(data, base + 16)?;
        let p_filesz = read_u64(data, base + 32)? as usize;
        match p_type {
            PT_LOAD => loads.push((p_vaddr, p_offset, p_filesz)),
            PT_DYNAMIC => dynamic = Some((p_offset, p_filesz)),
            _ => {}
        }
    }
    let (dyn_off, dyn_size) = dynamic.context("ELF 缺少 PT_DYNAMIC 段")?;
    let end = dyn_off
        .checked_add(dyn_size)
        .filter(|&end| end <= data.len())
        .context("PT_DYNAMIC 范围越界")?;

    let mut strtab_vaddr = None;
    let mut strsz = None;
    let mut needed = Vec::new();
    let mut off = dyn_off;
    while off + 16 <= end {
        let tag = i64::from_le_bytes(data[off..off + 8].try_into()?);
        let val = read_u64(data, off + 8)?;
        if tag == DT_NULL {
            break;
        }
        match tag {
            DT_STRTAB => strtab_vaddr = Some(val),
            DT_STRSZ => strsz = Some(val as usize),
            DT_NEEDED => needed.push(val as usize),
            _ => {}
        }
        off += 16;
    }
    let Some(strtab_vaddr) = strtab_vaddr else {
        return Ok(());
    };
    let strtab_off = loads
        .iter()
        .find_map(|&(vaddr, file_off, filesz)| {
            if strtab_vaddr >= vaddr && (strtab_vaddr - vaddr) < filesz as u64 {
                Some(file_off + (strtab_vaddr - vaddr) as usize)
            } else {
                None
            }
        })
        .context("无法映射 DT_STRTAB 虚拟地址到文件偏移")?;
    let strtab_end = strsz
        .and_then(|sz| strtab_off.checked_add(sz))
        .filter(|&e| e <= data.len())
        .unwrap_or(data.len());
    let strtab = &data[strtab_off..strtab_end];
    for idx in needed {
        let tail = strtab.get(idx..).context("DT_NEEDED 字符串偏移越界")?;
        let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        let lib = std::str::from_utf8(&tail[..nul]).context("DT_NEEDED 含非 UTF-8 字节")?;
        ensure!(
            !lib.starts_with("libc++.so") && !lib.starts_with("libc++abi.so"),
            "xta64 loader 禁止动态依赖 C++ 运行库: {lib}"
        );
    }
    Ok(())
}

fn patch_bytes(data: &mut [u8], interpreter: &str) -> Result<()> {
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

    let (interp_phdr, dynamic_range, ro_loads) = parse_program_headers(data)?;
    let slot = find_interp_slot(data, &ro_loads)?;

    data[slot.offset..slot.offset + INTERP_SLOT_SIZE].fill(0);
    data[slot.offset..slot.offset + interp_bytes.len()].copy_from_slice(interp_bytes);

    write_u64(data, interp_phdr + 8, slot.offset as u64)?;
    write_u64(data, interp_phdr + 16, slot.vaddr)?;
    write_u64(data, interp_phdr + 24, slot.paddr)?;
    write_u64(data, interp_phdr + 32, new_filesz as u64)?;
    write_u64(data, interp_phdr + 40, new_filesz as u64)?;

    let sections = SectionTable {
        offset: read_u64(data, 40)? as usize,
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
    convert_runpath_to_rpath(data, dyn_off, dyn_size)
}

fn parse_program_headers(data: &[u8]) -> Result<(usize, (usize, usize), Vec<LoadSegment>)> {
    let e_phoff = read_u64(data, 32)? as usize;
    let e_phentsize = read_u16(data, 54)? as usize;
    let e_phnum = read_u16(data, 56)? as usize;
    ensure!(
        e_phentsize >= 56,
        "异常 ELF64 program header 尺寸: {e_phentsize}"
    );

    let mut interp_phdr = None;
    let mut dynamic_range = None;
    let mut ro_loads = Vec::new();
    for i in 0..e_phnum {
        let base = e_phoff
            .checked_add(i * e_phentsize)
            .context("program header 偏移溢出")?;
        let p_type = read_u32(data, base)?;
        let p_flags = read_u32(data, base + 4)?;
        let p_offset = read_u64(data, base + 8)? as usize;
        let p_vaddr = read_u64(data, base + 16)?;
        let p_paddr = read_u64(data, base + 24)?;
        let p_filesz = read_u64(data, base + 32)? as usize;
        match p_type {
            PT_INTERP => interp_phdr = Some(base),
            PT_DYNAMIC => dynamic_range = Some((p_offset, p_filesz)),
            PT_LOAD if (p_flags & PF_W) == 0 => ro_loads.push(LoadSegment {
                offset: p_offset,
                vaddr: p_vaddr,
                paddr: p_paddr,
                filesz: p_filesz,
            }),
            _ => {}
        }
    }
    Ok((
        interp_phdr.context("ELF 缺少 PT_INTERP 段")?,
        dynamic_range.context("ELF 缺少 PT_DYNAMIC 段")?,
        ro_loads,
    ))
}

fn find_interp_slot(data: &[u8], ro_loads: &[LoadSegment]) -> Result<InterpSlot> {
    let mut found = None;
    for seg in ro_loads {
        let end = seg
            .offset
            .checked_add(seg.filesz)
            .filter(|&end| end <= data.len())
            .context("PT_LOAD 文件范围越界")?;
        let slice = &data[seg.offset..end];
        let mut cursor = 0;
        while let Some(rel) = find_subslice(&slice[cursor..], INTERP_SLOT_MAGIC) {
            let pos = cursor + rel;
            let file_off = seg.offset + pos;
            ensure!(
                file_off + INTERP_SLOT_SIZE <= end,
                "xta64_interp_slot 超出所属只读段范围"
            );
            let delta = pos as u64;
            ensure!(found.is_none(), "ELF 中发现多个 xta64_interp_slot 标记");
            found = Some(InterpSlot {
                offset: file_off,
                vaddr: seg.vaddr + delta,
                paddr: seg.paddr + delta,
            });
            cursor = pos + INTERP_SLOT_MAGIC.len();
        }
    }
    found.context("ELF 只读段中未找到 xta64_interp_slot 标记")
}

fn update_interp_section(
    data: &mut [u8],
    sections: SectionTable,
    slot: InterpSlot,
    size: u64,
) -> Result<()> {
    let shstr_hdr = sections.offset + sections.strndx * sections.entsize;
    let shstr_off = read_u64(data, shstr_hdr + 24)? as usize;
    let shstr_size = read_u64(data, shstr_hdr + 32)? as usize;
    let shstr_end = shstr_off
        .checked_add(shstr_size)
        .filter(|&end| end <= data.len())
        .context(".shstrtab 越界")?;

    for i in 0..sections.num {
        let sh = sections.offset + i * sections.entsize;
        let name_off = read_u32(data, sh)? as usize;
        if name_off >= shstr_size {
            continue;
        }
        let tail = &data[shstr_off + name_off..shstr_end];
        if tail.starts_with(b".interp\0") {
            write_u64(data, sh + 16, slot.vaddr)?;
            write_u64(data, sh + 24, slot.offset as u64)?;
            write_u64(data, sh + 32, size)?;
            break;
        }
    }
    Ok(())
}

fn convert_runpath_to_rpath(data: &mut [u8], dyn_off: usize, dyn_size: usize) -> Result<()> {
    let end = dyn_off
        .checked_add(dyn_size)
        .filter(|&end| end <= data.len())
        .context("PT_DYNAMIC 范围越界")?;
    let mut has_rpath = false;
    let mut off = dyn_off;
    while off + 16 <= end {
        let tag = i64::from_le_bytes(data[off..off + 8].try_into()?);
        if tag == DT_NULL {
            break;
        }
        if tag == DT_RUNPATH {
            data[off..off + 8].copy_from_slice(&DT_RPATH.to_le_bytes());
            has_rpath = true;
        } else if tag == DT_RPATH {
            has_rpath = true;
        }
        off += 16;
    }
    if !has_rpath {
        bail!("PT_DYNAMIC 中缺少 DT_RUNPATH/DT_RPATH 条目");
    }
    Ok(())
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    let slice = data.get(offset..offset + 2).context("ELF 读取 u16 越界")?;
    Ok(u16::from_le_bytes(slice.try_into()?))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let slice = data.get(offset..offset + 4).context("ELF 读取 u32 越界")?;
    Ok(u32::from_le_bytes(slice.try_into()?))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64> {
    let slice = data.get(offset..offset + 8).context("ELF 读取 u64 越界")?;
    Ok(u64::from_le_bytes(slice.try_into()?))
}

fn write_u64(data: &mut [u8], offset: usize, value: u64) -> Result<()> {
    let slice = data
        .get_mut(offset..offset + 8)
        .context("ELF 写入 u64 越界")?;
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
        patch_bytes(&mut elf, target).unwrap();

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
}
