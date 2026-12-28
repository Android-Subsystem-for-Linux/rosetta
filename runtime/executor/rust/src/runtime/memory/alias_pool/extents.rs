//! `AliasPool` 空闲区间分配器、VMA 扩展区计数与连续共享后备预分配（Extent Coalescing）。
use super::*;

impl AliasPool {
    /// 批量连续扩展区预分配：为同一后备的连续 `host_off_16k` 序列合并成单次 `mmap`（Extent Coalescing），
    /// 显著压低大型非对齐 `.so` 占用的内核 VMA 数量。
    pub(in crate::runtime) fn ensure_shared_extent(
        &mut self,
        resource: &Arc<FileResource>,
        writable: bool,
        shared: bool,
        start_host_off: u64,
        count: u32,
    ) -> Result<(), AliasAllocError> {
        let mut cursor = 0u32;
        while cursor < count {
            let off = start_host_off + u64::from(cursor) * self.slot_bytes as u64;
            let key = AliasKey {
                resource_id: resource.id(),
                host_off_16k: off,
                writable,
                shared,
            };
            if self.by_key.contains_key(&key) {
                cursor += 1;
                continue;
            }
            let mut run = 1u32;
            while cursor + run < count {
                let next_off = start_host_off + u64::from(cursor + run) * self.slot_bytes as u64;
                let next_key = AliasKey {
                    resource_id: resource.id(),
                    host_off_16k: next_off,
                    writable,
                    shared,
                };
                if self.by_key.contains_key(&next_key) {
                    break;
                }
                run += 1;
            }
            let mut offset_in_run = 0u32;
            while offset_in_run < run {
                if self.mapped_extents.len() >= self.vma_budget {
                    return Err(AliasAllocError::NeedsEviction);
                }
                let want = run - offset_in_run;
                let Some((base_slot, got)) = self.alloc_up_to(want) else {
                    return Err(AliasAllocError::NeedsEviction);
                };
                let map_off = off + u64::from(offset_in_run) * self.slot_bytes as u64;
                let prot = if writable {
                    libc::PROT_READ | libc::PROT_WRITE
                } else {
                    libc::PROT_READ
                };
                let flags = libc::MAP_FIXED
                    | if shared {
                        libc::MAP_SHARED
                    } else {
                        libc::MAP_PRIVATE
                    };
                // SAFETY: 新分配的连续空闲槽区间均为 `PROT_NONE`，无并发读者。
                let res = unsafe {
                    self.reservation.replace(
                        base_slot as usize * self.slot_bytes,
                        got as usize * self.slot_bytes,
                        prot,
                        flags,
                        Some(resource.file().as_fd()),
                        map_off,
                    )
                };
                self.finish_map_replace(base_slot, got, res)?;
                self.record_extent(base_slot, got);
                let epoch = self.next_epoch();
                for i in 0..got {
                    let slot_idx = base_slot + i;
                    let slot_key = AliasKey {
                        resource_id: resource.id(),
                        host_off_16k: map_off + u64::from(i) * self.slot_bytes as u64,
                        writable,
                        shared,
                    };
                    self.slots[slot_idx as usize] = Some(SlotMeta {
                        kind: SlotKind::Shared(slot_key),
                        resident_vpns: Vec::new(),
                        last_used: epoch,
                        _backing: Some(Arc::clone(resource)),
                    });
                    self.by_key.insert(slot_key, slot_idx);
                }
                offset_in_run += got;
            }
            cursor += run;
        }
        Ok(())
    }

    pub(super) fn reset_slots(&mut self, mut slots: Vec<u32>) -> Result<(), AliasAllocError> {
        slots.sort_unstable();
        slots.dedup();
        let mut idx = 0;
        while idx < slots.len() {
            let start = slots[idx];
            let mut count = 1u32;
            while idx + (count as usize) < slots.len()
                && slots[idx + count as usize] == start + count
            {
                count += 1;
            }
            // SAFETY: 调用方已确保处于 `RunControl::suspend()` 或独占测试上下文，无并发读者。
            let res = unsafe {
                self.reservation.reset(
                    start as usize * self.slot_bytes,
                    count as usize * self.slot_bytes,
                )
            };
            self.finish_reset_replace(start, count, res)?;
            self.remove_extent(start, count);
            self.free_run(start, count);
            idx += count as usize;
        }
        Ok(())
    }

    pub(super) fn finish_map_replace(
        &mut self,
        start: u32,
        count: u32,
        result: Result<(), FixedError>,
    ) -> Result<(), AliasAllocError> {
        match result {
            Ok(()) => Ok(()),
            Err(FixedError::BeforeUpdate(error)) => {
                self.free_run(start, count);
                Err(AliasAllocError::System(error))
            }
            Err(FixedError::NativeUpdate(original)) => {
                match self.reservation.reacquire(
                    start as usize * self.slot_bytes,
                    count as usize * self.slot_bytes,
                ) {
                    Ok(()) => {
                        self.remove_extent(start, count);
                        self.free_run(start, count);
                        Err(AliasAllocError::System(original))
                    }
                    Err(recovery) => Err(AliasAllocError::Unusable { original, recovery }),
                }
            }
        }
    }

    pub(super) fn finish_reset_replace(
        &mut self,
        start: u32,
        count: u32,
        result: Result<(), FixedError>,
    ) -> Result<(), AliasAllocError> {
        match result {
            Ok(()) => Ok(()),
            Err(FixedError::BeforeUpdate(error)) => Err(AliasAllocError::System(error)),
            Err(FixedError::NativeUpdate(original)) => {
                match self.reservation.reacquire(
                    start as usize * self.slot_bytes,
                    count as usize * self.slot_bytes,
                ) {
                    Ok(()) => {
                        self.remove_extent(start, count);
                        self.free_run(start, count);
                        Err(AliasAllocError::System(original))
                    }
                    Err(recovery) => Err(AliasAllocError::Unusable { original, recovery }),
                }
            }
        }
    }

    pub(super) fn alloc_run(&mut self, need: u32) -> Option<u32> {
        let (&start, &len) = self.free_runs.iter().find(|&(_, &len)| len >= need)?;
        self.free_runs.remove(&start);
        if len > need {
            self.free_runs.insert(start + need, len - need);
        }
        Some(start)
    }

    pub(super) fn alloc_up_to(&mut self, max_need: u32) -> Option<(u32, u32)> {
        if let Some(start) = self.alloc_run(max_need) {
            return Some((start, max_need));
        }
        let (&start, &len) = self.free_runs.iter().max_by_key(|&(_, &len)| len)?;
        self.free_runs.remove(&start);
        Some((start, len))
    }

    pub(super) fn free_run(&mut self, mut start: u32, mut len: u32) {
        if len == 0 {
            return;
        }
        if let Some((&prev_start, &prev_len)) = self.free_runs.range(..start).next_back()
            && prev_start + prev_len == start
        {
            self.free_runs.remove(&prev_start);
            start = prev_start;
            len += prev_len;
        }
        if let Some(&next_len) = self.free_runs.get(&(start + len)) {
            self.free_runs.remove(&(start + len));
            len += next_len;
        }
        self.free_runs.insert(start, len);
    }

    pub(super) fn record_extent(&mut self, start: u32, len: u32) {
        self.mapped_extents.insert(start, len);
    }

    pub(super) fn remove_extent(&mut self, start: u32, len: u32) {
        let end = start + len;
        let overlapping: Vec<(u32, u32)> = self
            .mapped_extents
            .range(..end)
            .rev()
            .take_while(|&(&s, &l)| s + l > start)
            .map(|(&s, &l)| (s, l))
            .collect();
        for (ext_start, ext_len) in overlapping {
            let ext_end = ext_start + ext_len;
            self.mapped_extents.remove(&ext_start);
            if ext_start < start {
                self.mapped_extents.insert(ext_start, start - ext_start);
            }
            if ext_end > end {
                self.mapped_extents.insert(end, ext_end - end);
            }
        }
    }
}
