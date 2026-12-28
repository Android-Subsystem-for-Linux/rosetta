//! `Gate` 客体状态窗口边界检查、4 KiB 平坦 PTE 翻译与容错读写。
use super::Gate;
use crate::{
    runtime::{asm, memory::subpage::SubpageTable},
    soft_mmu::{PTE_EFF_R, PTE_EFF_W},
    state::Frame,
};
use std::io;

/// 执行状态复制访问故障，带缺页处理所需的精确 guest 地址。
#[derive(Debug, thiserror::Error)]
#[error("execution state access fault at {address:#x}, write={write}")]
pub(in crate::runtime) struct AccessFault {
    pub address: u64,
    pub write: bool,
}

impl Gate {
    #[inline]
    pub(super) fn window(frame: &Frame) -> (u64, u64, u64) {
        (frame.window_base, frame.window_size, frame.page_table)
    }

    /// # Safety
    /// 调用方保证当前线程已安装 runtime 信号处置并放行同步 SIGSEGV/SIGBUS，且 `window` 仍存活。
    pub(super) unsafe fn resident(
        window: (u64, u64, u64),
        pointer: u64,
        length: usize,
        write: bool,
    ) -> io::Result<()> {
        Self::check_bounds(window, pointer, length)?;
        let page = crate::runtime::memory::AddressSpace::PAGE_SIZE;
        let mut address = pointer;
        while address < pointer + length as u64 {
            let actual = Self::translate_host(window, address, 1, write)?;
            let mut byte = [0];
            // SAFETY: 范围位于窗口或驻留别名槽内；叶函数的信号修正处理同步故障。
            let probe = unsafe {
                asm::source_copy(&mut byte, actual).and_then(|()| {
                    if write {
                        asm::probe_write_u8(actual)
                    } else {
                        Ok(())
                    }
                })
            };
            // 读探针也可能遇到完全未映射的页，建立映射时仍需满足调用方的写权限。
            probe.map_err(|fault| Self::access_fault_at(address, actual, 1, fault, write))?;
            address = (address & !(page - 1)) + page;
        }
        Ok(())
    }

    pub(super) fn host(window: (u64, u64, u64), pointer: u64, length: usize) -> io::Result<u64> {
        Self::check_bounds(window, pointer, length)?;
        Ok(window.0 + pointer)
    }

    pub(super) fn check_bounds(
        window: (u64, u64, u64),
        pointer: u64,
        length: usize,
    ) -> io::Result<()> {
        let size = window.1;
        match pointer.checked_add(length as u64) {
            Some(end) if pointer != 0 && end <= size => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "execution state {pointer:#x}+{length:#x} outside guest window size={size:#x}"
                ),
            )),
        }
    }

    pub(super) fn translate_host(
        window: (u64, u64, u64),
        guest_addr: u64,
        length: usize,
        write: bool,
    ) -> io::Result<u64> {
        Self::check_bounds(window, guest_addr, length)?;
        let (base, size, page_table) = window;
        if page_table == 0 {
            return Ok(base + guest_addr);
        }
        let required = if write { PTE_EFF_W } else { PTE_EFF_R };
        let fault = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                AccessFault {
                    address: guest_addr,
                    write,
                },
            )
        };
        // SAFETY: `page_table` 来自活跃地址空间的 `SubpageTable`，覆盖 `size`。
        let pte =
            unsafe { SubpageTable::read_raw(page_table, size, guest_addr) }.ok_or_else(fault)?;
        if pte == 0 {
            return Ok(base + guest_addr);
        }
        if pte & required == 0 {
            return Err(fault());
        }
        Ok(SubpageTable::translate_host(base, guest_addr, pte))
    }

    /// # Safety
    /// 与 [`Self::resident`] 相同。
    pub(super) unsafe fn read(
        window: (u64, u64, u64),
        pointer: u64,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        Self::check_bounds(window, pointer, bytes.len())?;
        if window.2 == 0 {
            let address = window.0 + pointer;
            // SAFETY: 地址在窗口内；信号修正返回同步复制故障的地址。
            return unsafe { asm::source_copy(bytes, address) }.map_err(|fault| {
                Self::access_fault_at(pointer, address, bytes.len(), fault, false)
            });
        }
        let page = crate::runtime::memory::AddressSpace::PAGE_SIZE;
        let mut off = 0usize;
        while off < bytes.len() {
            let cur = pointer + off as u64;
            let next_page = (cur & !(page - 1)) + page;
            let chunk = ((next_page - cur) as usize).min(bytes.len() - off);
            let host = Self::translate_host(window, cur, chunk, false)?;
            // SAFETY: `host` 经 4 KiB PTE 验证可读，同步信号处置已安装。
            unsafe { asm::source_copy(&mut bytes[off..off + chunk], host) }
                .map_err(|fault| Self::access_fault_at(cur, host, chunk, fault, false))?;
            off += chunk;
        }
        Ok(())
    }

    /// # Safety
    /// 与 [`Self::resident`] 相同。
    pub(super) unsafe fn write(
        window: (u64, u64, u64),
        pointer: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        Self::check_bounds(window, pointer, bytes.len())?;
        if window.2 == 0 {
            let address = window.0 + pointer;
            // SAFETY: 地址在窗口内；信号修正返回同步复制故障的地址。
            return unsafe { asm::guest_write(address, bytes) }.map_err(|fault| {
                Self::access_fault_at(pointer, address, bytes.len(), fault, true)
            });
        }
        let page = crate::runtime::memory::AddressSpace::PAGE_SIZE;
        let mut off = 0usize;
        while off < bytes.len() {
            let cur = pointer + off as u64;
            let next_page = (cur & !(page - 1)) + page;
            let chunk = ((next_page - cur) as usize).min(bytes.len() - off);
            let host = Self::translate_host(window, cur, chunk, true)?;
            // SAFETY: `host` 经 4 KiB PTE 验证可写，同步信号处置已安装。
            unsafe { asm::guest_write(host, &bytes[off..off + chunk]) }
                .map_err(|fault| Self::access_fault_at(cur, host, chunk, fault, true))?;
            off += chunk;
        }
        Ok(())
    }

    #[cold]
    pub(super) fn access_fault_at(
        guest_start: u64,
        host_start: u64,
        length: usize,
        fault: u64,
        write: bool,
    ) -> io::Error {
        if (host_start..host_start + length as u64).contains(&fault) {
            io::Error::new(
                io::ErrorKind::InvalidData,
                AccessFault {
                    address: guest_start + (fault - host_start),
                    write,
                },
            )
        } else {
            io::Error::other(format!(
                "execution copy fault outside guest range {host_start:#x}+{length:#x}: {fault:#x}"
            ))
        }
    }
}
