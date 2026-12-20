use super::*;

impl AddressSpace {
    pub(super) fn range(start: u64, length: u64) -> io::Result<Range<u64>> {
        if length == 0
            || !start.is_multiple_of(Self::PAGE_SIZE)
            || !length.is_multiple_of(Self::PAGE_SIZE)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok(start
            ..start
                .checked_add(length)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?)
    }

    /// 只转换几何，不创建 Rust 字节引用，也不证明逻辑访问权限。
    pub fn host_address(&self, start: u64, length: u64) -> io::Result<u64> {
        let (stub, offset) = self.select(start, length)?;
        let owner = if stub { &self.stub } else { &self.guest };
        Ok(owner.as_ref().expect("selected live reservation").base() + offset as u64)
    }

    pub(super) fn select(&self, start: u64, length: u64) -> io::Result<(bool, usize)> {
        self.live()?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        if length == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        if end <= self.capacity()? {
            return Ok((false, start as usize));
        }
        let stub_end = self.stub_start + self.stub.as_ref().expect("live stub").capacity() as u64;
        if start >= self.stub_start && end <= stub_end {
            return Ok((true, (start - self.stub_start) as usize));
        }
        Err(io::Error::from_raw_os_error(libc::ENOMEM))
    }

    pub(super) fn slot(&mut self, stub: bool) -> &mut Option<Reservation> {
        if stub {
            &mut self.stub
        } else {
            &mut self.guest
        }
    }

    /// 上游全空间清扫先与两个实际逻辑投影相交，不能传给宿主直接 munmap。
    ///
    /// # Safety
    /// 调用方负责停止/同步依赖这些映射的执行和协议视图。返回 Unusable 后
    /// 不得继续执行；已经放弃的区域不会再参与总范围析构。
    pub unsafe fn unmap(&mut self, start: u64, length: u64) -> Result<(), MappingError> {
        self.live()?;
        let range = Self::range(start, length)?;
        let spans = [
            (false, 0..self.capacity()?),
            (
                true,
                self.stub_start
                    ..self.stub_start + self.stub.as_ref().expect("live stub").capacity() as u64,
            ),
        ];
        // 两个实际投影先全部预检，不能清完 guest 后才发现后半命中协议页。
        for (_, span) in &spans {
            self.ensure_not_protocol(range.start.max(span.start)..range.end.min(span.end))?;
        }
        for (stub, span) in spans {
            let lo = range.start.max(span.start);
            let hi = range.end.min(span.end);
            if lo >= hi {
                continue;
            }
            let offset = (lo - span.start) as usize;
            let length = (hi - lo) as usize;
            let mut owner =
                std::mem::ManuallyDrop::new(self.slot(stub).take().expect("live owner"));
            let result = unsafe { owner.reset(offset, length) };
            self.finish_fixed(stub, offset, length, lo..hi, owner, result)?;
            self.ledger
                .as_mut()
                .expect("restored ledger")
                .remove(lo..hi)
                .map_err(Self::ledger_error)?;
        }
        self.faults.retain(|page, _| !range.contains(page));
        self.folded_readonly.retain(|page| !range.contains(page));
        if range.start == 0 && range.end >= self.capacity()? {
            self.execution = None;
        }
        Ok(())
    }
}
