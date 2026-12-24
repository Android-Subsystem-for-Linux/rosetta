use super::*;
use crate::runtime::memory::FixedError;
use asl_abi_shim::ExecutionBridgeCache;
use std::{mem::ManuallyDrop, os::fd::AsFd};

impl AddressSpace {
    pub(super) fn finish_fixed(
        &mut self,
        stub: bool,
        offset: usize,
        length: usize,
        logical: Range<u64>,
        mut owner: ManuallyDrop<Reservation>,
        result: Result<(), FixedError>,
    ) -> Result<(), MappingError> {
        match result {
            Ok(()) => {
                *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                Ok(())
            }
            Err(FixedError::BeforeUpdate(error)) => {
                *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                Err(MappingError::System(error))
            }
            Err(FixedError::NativeUpdate(original)) => match owner.reacquire(offset, length) {
                Ok(()) => {
                    *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                    self.ledger
                        .as_mut()
                        .expect("live ledger")
                        .remove(logical)
                        .map_err(Self::ledger_error)?;
                    Err(MappingError::System(original))
                }
                Err(recovery) => {
                    // ManuallyDrop 在记录错误之前已禁止整区析构，不解除未知页。
                    self.ledger = None;
                    Err(MappingError::Unusable { original, recovery })
                }
            },
        }
    }

    /// 应用既定 stub mmap 参数；FD id 从现有资源表解析，返回逻辑地址。
    ///
    /// # Safety
    /// 调用方负责执行/源码/共享视图同步；Unusable 后必须停止本地址空间，
    /// 不能把原先取得的原生地址交给下一次执行。
    pub unsafe fn map(&mut self, arguments: [u64; 6]) -> Result<u64, MappingError> {
        let [start, length, protection, flags, fd, offset] = arguments;
        let range = Self::range(start, length)?;
        let (stub, relative) = self.select(start, length)?;
        self.ensure_not_protocol(range.clone())?;
        let protection =
            i32::try_from(protection).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        let flags = i32::try_from(flags).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        if protection & !(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        let resource = if flags & libc::MAP_ANONYMOUS != 0 {
            None
        } else {
            Some(self.files.get(fd)?)
        };
        if let Some(resource) = &resource {
            if resource.path_only() {
                return Err(io::Error::from_raw_os_error(libc::EBADF).into());
            }
            if !resource.readable() {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            if flags & libc::MAP_SHARED != 0
                && protection & libc::PROT_WRITE != 0
                && !resource.writable()
            {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            offset
                .checked_add(length)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        }
        let execution = resource
            .as_ref()
            .and_then(|resource| resource.execution())
            .map(|image| image.config);
        if let Some(config) = execution {
            // 一个地址空间只有一组 x64 编译条件；直接调用缓存与原生代码位图均经窗口访问。
            let capacity = self.capacity()?;
            let bitmap_bytes = capacity.div_ceil(1 << 15);
            if self
                .execution
                .as_deref()
                .is_some_and(|current| *current != config)
                || config.bridge_cache != 0
                    && config
                        .bridge_cache
                        .checked_add(size_of::<ExecutionBridgeCache>() as u64)
                        .is_none_or(|end| end > capacity)
                || config.native_code_bitmap != 0
                    && config
                        .native_code_bitmap
                        .checked_add(bitmap_bytes)
                        .is_none_or(|end| end > capacity)
            {
                return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
            }
        }
        let entry = Entry {
            end: range.end,
            offset: if resource.is_some() { offset } else { 0 },
            protection,
            protocol: false,
            flags,
            resource,
        };
        let length =
            usize::try_from(length).map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let mut owner = ManuallyDrop::new(self.slot(stub).take().expect("selected live owner"));
        let result = unsafe {
            owner.replace(
                relative,
                length,
                Self::native_protection(protection),
                flags,
                entry
                    .resource
                    .as_ref()
                    .map(|resource| resource.file().as_fd()),
                offset,
            )
        };
        self.finish_fixed(stub, relative, length, range, owner, result)?;
        self.ledger
            .as_mut()
            .expect("restored ledger")
            .replace(start, entry)
            .map_err(Self::ledger_error)?;
        if let Some(config) = execution {
            self.execution = Some(Box::new(config));
        }
        Ok(start)
    }

    /// 按已有映射的顺序提交，后段权限错误保留已成功的前缀，不假称事务回滚。
    ///
    /// # Safety
    /// 与 map 的执行/视图同步要求相同。未能确定实际权限时使本地址空间不可用，
    /// 调用方必须停止执行；连续预留的所有者仍可安全析构。
    pub unsafe fn protect(
        &mut self,
        start: u64,
        length: u64,
        protection: i32,
    ) -> Result<(), MappingError> {
        let range = Self::range(start, length)?;
        self.select(start, length)?;
        self.ensure_not_protocol(range.clone())?;
        if protection & !(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        let entries = self
            .ledger
            .as_ref()
            .expect("live ledger")
            .overlapping(range.clone());
        let mut next = start;
        for (lo, entry) in entries {
            if lo > next {
                return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
            }
            let end = entry.end.min(range.end);
            if let Some(resource) = &entry.resource
                && entry.flags & libc::MAP_SHARED != 0
                && protection & libc::PROT_WRITE != 0
                && !resource.writable()
            {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            let (stub, relative) = self.select(next, end - next)?;
            if let Err(original) = self.slot(stub).as_mut().expect("live owner").protect(
                relative,
                (end - next) as usize,
                Self::native_protection(protection),
            ) {
                self.ledger = None;
                return Err(MappingError::Unusable {
                    original,
                    recovery: io::Error::other("native protection may be partially changed"),
                });
            }
            self.ledger
                .as_mut()
                .expect("live ledger")
                .protect(next..end, protection)
                .map_err(Self::ledger_error)?;
            next = end;
        }
        if next != range.end {
            return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
        }
        Ok(())
    }
}
