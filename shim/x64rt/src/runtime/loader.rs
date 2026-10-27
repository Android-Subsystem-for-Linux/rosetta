//! x64 ELF 的真实 guest 文件映射、load bias、bss 与最终页权限。
use crate::elf::{Image, LoadSegment};
use goblin::elf::header::ET_DYN;
use std::{fs::File, io::Read, os::fd::AsRawFd, path::Path};

pub struct Loader {
    file: File,
    image: Image,
}

pub struct MappedImage {
    pub entry: u64,
    pub phdr: u64,
    pub phent: u16,
    pub phnum: u16,
    pub load_bias: u64,
    pub interpreter: Option<String>,
}

impl Loader {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file =
            File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let image = Image::parse(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self { file, image })
    }

    pub fn map(self, allow_uninterpreted: bool) -> Result<MappedImage, String> {
        if !allow_uninterpreted && self.image.kind == ET_DYN && self.image.interpreter.is_none() {
            return Err("ET_DYN without PT_INTERP is not implemented".into());
        }
        let (first, last, alignment) = self.image.span()?;
        let base = if self.image.kind == ET_DYN {
            self.reserve_dynamic(first, last, alignment)?
        } else {
            self.reserve_fixed(first, last)?
        };
        let bias = base
            .checked_sub(first)
            .ok_or_else(|| format!("ET_DYN base {base:#x} is below {first:#x}"))?;
        for segment in &self.image.segments {
            self.map_segment(segment, bias)?;
        }
        Ok(MappedImage {
            entry: self
                .image
                .entry
                .checked_add(bias)
                .ok_or("entry overflows")?,
            phdr: self.image.phdr.checked_add(bias).ok_or("phdr overflows")?,
            phent: self.image.phent,
            phnum: self.image.phnum,
            load_bias: bias,
            interpreter: self.image.interpreter.clone(),
        })
    }

    fn reserve_fixed(&self, first: u64, last: u64) -> Result<u64, String> {
        let length =
            usize::try_from(last - first).map_err(|_| "ELF span is too large".to_string())?;
        // SAFETY: ET_EXEC要求精确地址；NOREPLACE只预留不覆盖已有映射。
        let mapped = unsafe {
            libc::mmap(
                first as *mut libc::c_void,
                length,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(format!(
                "reserve ET_EXEC {first:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if mapped as u64 != first {
            return Err(format!(
                "ET_EXEC address changed: requested={first:#x} actual={:#x}",
                mapped as u64
            ));
        }
        Ok(first)
    }

    fn reserve_dynamic(&self, first: u64, last: u64, alignment: u64) -> Result<u64, String> {
        let length = (last - first)
            .checked_add(alignment - 1)
            .ok_or("dynamic reservation overflows")?;
        let length = usize::try_from(length).map_err(|_| "ELF span is too large".to_string())?;
        // SAFETY: 先由内核选择完整连续区域，再按ELF最大对齐裁剪，不覆盖其他映射。
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(format!(
                "reserve ET_DYN span {first:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let raw = raw as u64;
        let start = Self::align_to(raw, alignment)?;
        let end = start
            .checked_add(last - first)
            .ok_or("dynamic load end overflows")?;
        let raw_end = raw
            .checked_add(length as u64)
            .ok_or("dynamic reservation end overflows")?;
        if start > raw {
            Self::unmap(raw, start - raw)?;
        }
        if end < raw_end {
            Self::unmap(end, raw_end - end)?;
        }
        Ok(start)
    }

    fn align_to(value: u64, alignment: u64) -> Result<u64, String> {
        value
            .checked_add(alignment - 1)
            .map(|value| value & !(alignment - 1))
            .ok_or_else(|| format!("load alignment overflows at {value:#x}"))
    }

    fn unmap(address: u64, length: u64) -> Result<(), String> {
        // SAFETY: 仅裁剪刚取得的动态预留区的前后页，范围来自实际mmap返回值。
        if unsafe { libc::munmap(address as *mut libc::c_void, length as usize) } != 0 {
            return Err(format!(
                "munmap reservation {address:#x}+{length:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    fn map_segment(&self, segment: &LoadSegment, bias: u64) -> Result<(), String> {
        if segment.memsz == 0 {
            return Ok(());
        }
        let vaddr = segment
            .vaddr
            .checked_add(bias)
            .ok_or("segment address overflows")?;
        let start = Image::align_down(vaddr);
        let end = Image::align_up(
            vaddr
                .checked_add(segment.memsz)
                .ok_or("segment end overflows")?,
        )?;
        let length =
            usize::try_from(end - start).map_err(|_| "PT_LOAD is too large".to_string())?;
        let file_offset = Image::align_down(segment.offset);
        let mut protection = 0;
        if segment.flags & 4 != 0 {
            protection |= libc::PROT_READ;
        }
        if segment.flags & 2 != 0 {
            protection |= libc::PROT_WRITE;
        }
        if segment.flags & 1 != 0 {
            protection |= libc::PROT_EXEC;
        }
        let initial_protection = if segment.memsz > segment.filesz {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            protection
        };
        let anonymous = segment.filesz == 0;
        let flags =
            libc::MAP_PRIVATE | libc::MAP_FIXED | if anonymous { libc::MAP_ANONYMOUS } else { 0 };
        let (fd, offset) = if anonymous {
            (-1, 0)
        } else {
            (self.file.as_raw_fd(), file_offset as libc::off_t)
        };
        // SAFETY: 预留区已由本Loader独占；文件映射使用打开的FD，匿名bss不引用FD。
        let mapped = unsafe {
            libc::mmap(
                start as *mut libc::c_void,
                length,
                initial_protection,
                flags,
                fd,
                offset,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(format!(
                "mmap PT_LOAD {start:#x}+{length:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if mapped as u64 != start {
            return Err(format!(
                "PT_LOAD address changed: requested={start:#x} actual={:#x}",
                mapped as u64
            ));
        }
        let data_end = vaddr
            .checked_add(segment.filesz)
            .ok_or("segment data end overflows")?;
        let zero_start = Image::align_up(data_end)?;
        if zero_start < end {
            let zero_length = usize::try_from(end - zero_start).unwrap();
            // SAFETY: 只替换刚成功映射的bss整页，不覆盖其他映射。
            let zeroed = unsafe {
                libc::mmap(
                    zero_start as *mut libc::c_void,
                    zero_length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            if zeroed == libc::MAP_FAILED {
                return Err(format!(
                    "mmap PT_LOAD bss {zero_start:#x}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        let tail_end = zero_start.min(end);
        if segment.memsz > segment.filesz && tail_end > data_end {
            // SAFETY: data_end在已映射段内；尾页到页尾的区间属于该段且当前可写。
            unsafe {
                std::ptr::write_bytes(
                    data_end as *mut u8,
                    0,
                    usize::try_from(tail_end - data_end).unwrap(),
                );
            }
        }
        if initial_protection != protection {
            // SAFETY: 范围仍属于本次PT_LOAD，最终权限与ELF p_flags一致。
            if unsafe { libc::mprotect(start as *mut libc::c_void, length, protection) } != 0 {
                return Err(format!(
                    "mprotect PT_LOAD {start:#x}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }
}
