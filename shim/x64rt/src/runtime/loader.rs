//! x64 ELF 的真实 guest 文件映射、bss 与最终页权限。
use crate::elf::{Image, LoadSegment};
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

    pub fn map(self) -> Result<MappedImage, String> {
        for segment in &self.image.segments {
            self.map_segment(segment)?;
        }
        Ok(MappedImage {
            entry: self.image.entry,
            phdr: self.image.phdr,
            phent: self.image.phent,
            phnum: self.image.phnum,
        })
    }

    fn map_segment(&self, segment: &LoadSegment) -> Result<(), String> {
        if segment.memsz == 0 {
            return Ok(());
        }
        let start = Image::align_down(segment.vaddr);
        let end = Image::align_up(segment.vaddr + segment.memsz)?;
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
        let flags = libc::MAP_PRIVATE
            | if anonymous {
                libc::MAP_ANONYMOUS
            } else {
                libc::MAP_FIXED_NOREPLACE
            };
        let (flags, fd, offset) = if anonymous {
            (flags | libc::MAP_FIXED_NOREPLACE, -1, 0)
        } else {
            (flags, self.file.as_raw_fd(), file_offset as libc::off_t)
        };
        // SAFETY: start/end来自已校验的ELF范围；匿名bss不引用FD，文件映射使用打开的FD。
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
        let data_end = segment.vaddr + segment.filesz;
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
