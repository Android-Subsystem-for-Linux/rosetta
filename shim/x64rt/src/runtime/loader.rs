//! x64 ELF 的真实 guest 文件映射、load bias、bss 与最终页权限。
use crate::elf::{DynamicRelocation, Image, LoadSegment, RelocationValue};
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
    pub program_break: u64,
}

impl Loader {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
        Self::from_file(file, path)
    }

    pub fn from_file(mut file: File, display: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| format!("read {}: {error}", display.display()))?;
        let image =
            Image::parse(&bytes).map_err(|error| format!("{}: {error}", display.display()))?;
        Ok(Self { file, image })
    }

    pub fn map(self) -> Result<MappedImage, String> {
        let (first, last, alignment) = self.image.span()?;
        let base = if self.image.kind == ET_DYN {
            self.reserve_dynamic(first, last, alignment)?
        } else {
            self.reserve_fixed(first, last)?
        };
        let bias = base
            .checked_sub(first)
            .ok_or_else(|| format!("ET_DYN base {base:#x} is below {first:#x}"))?;
        let program_break = last.checked_add(bias).ok_or("program break overflows")?;
        for segment in &self.image.segments {
            self.map_segment(segment, bias)?;
        }
        self.apply_relocations(bias)?;
        for segment in &self.image.segments {
            self.protect_segment(segment, bias)?;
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
            program_break,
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
                libc::PROT_READ | libc::PROT_WRITE,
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
        Ok(())
    }

    fn apply_relocations(&self, bias: u64) -> Result<(), String> {
        for relocation in &self.image.relocations {
            match self.image.relocation_value(relocation, bias, |_| None)? {
                RelocationValue::None => {}
                RelocationValue::Absolute(value) => {
                    self.write_relocation(relocation, bias, &value.to_le_bytes())?;
                }
                RelocationValue::Relative(value) => {
                    self.write_relocation(relocation, bias, &value.to_le_bytes())?;
                }
            }
        }
        Ok(())
    }

    fn write_relocation(
        &self,
        relocation: &DynamicRelocation,
        bias: u64,
        bytes: &[u8],
    ) -> Result<(), String> {
        let end = relocation
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or("relocation target overflows")?;
        let mapped = self.image.segments.iter().any(|segment| {
            relocation.offset >= segment.vaddr
                && segment
                    .vaddr
                    .checked_add(segment.memsz)
                    .is_some_and(|segment_end| end <= segment_end)
        });
        if !mapped {
            return Err(format!(
                "relocation target is outside PT_LOAD: offset={:#x} size={}",
                relocation.offset,
                bytes.len()
            ));
        }
        let address = relocation
            .offset
            .checked_add(bias)
            .ok_or("relocated address overflows")?;
        // SAFETY: 目标区间已核对在本次装载的PT_LOAD内；最终页权限恢复前全部映射可写。
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
        }
        Ok(())
    }

    fn protect_segment(&self, segment: &LoadSegment, bias: u64) -> Result<(), String> {
        if segment.memsz == 0 {
            return Ok(());
        }
        let vaddr = segment
            .vaddr
            .checked_add(bias)
            .ok_or("segment protection address overflows")?;
        let start = Image::align_down(vaddr);
        let end = Image::align_up(
            vaddr
                .checked_add(segment.memsz)
                .ok_or("segment protection end overflows")?,
        )?;
        let length = usize::try_from(end - start).map_err(|_| "PT_LOAD is too large")?;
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
        // SAFETY: 范围属于本次成功映射的PT_LOAD；重定位已结束，恢复ELF声明的最终权限。
        if unsafe { libc::mprotect(start as *mut libc::c_void, length, protection) } != 0 {
            return Err(format!(
                "mprotect PT_LOAD {start:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}
