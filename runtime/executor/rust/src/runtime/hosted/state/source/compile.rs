use super::*;
use crate::ir::Operation;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Read(#[from] io::Error),
}

impl State {
    /// 16 KiB 宿主 Mixed 页单步编译：普通指令仅读 1 条按 `SoftMmuMode::SingleStep` 锁外编译；
    /// 若入口为 A64 `LDXR`/`LDAXR`/`LDXP`/`LDAXP`（如 `AliasBusRetry` 命中独占载入），则扫描完整
    /// 闭合独占区并校核是否可容纳于每线程暂存页，避免 `Block::linear` 触发 4 字节跨度预算错误。
    pub(in super::super) fn compile_single_step_soft_mmu(
        &self,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Option<Artifact>> {
        let target = self
            .code
            .lock()
            .expect("hosted code poisoned")
            .target_for(isa);
        let bytes = {
            let space = self.space.lock().expect("hosted address space poisoned");
            let mut longest = if isa == Isa::A64 { 4 } else { 15 };
            if isa != Isa::A64 {
                let page_size = AddressSpace::PAGE_SIZE;
                let in_page = (page_size - (pc & (page_size - 1))) as usize;
                if longest > in_page {
                    let next_page = (pc & !(page_size - 1)).wrapping_add(page_size);
                    if next_page == 0
                        || space.is_execution_mapping(next_page)?
                        || (isa == Isa::X64 && space.is_native_code(next_page)?)
                    {
                        longest = in_page;
                    }
                }
            }
            let Ok(bytes) = space.read_code(pc, longest) else {
                return Ok(None);
            };
            bytes
        };
        let Ok(instruction) = crate::frontend::decode(isa, &bytes, pc, target.guest_a64()) else {
            return Ok(None);
        };
        let block = if matches!(
            instruction.operation,
            Operation::ExclusiveLoad { .. } | Operation::ExclusiveLoadPair { .. }
        ) {
            let page = pc & !(AddressSpace::PAGE_SIZE - 1);
            let mut page_bytes = {
                let space = self.space.lock().expect("hosted address space poisoned");
                let Ok(bytes) = space.read_code(page, AddressSpace::PAGE_SIZE as usize) else {
                    return Ok(None);
                };
                bytes
            };
            page_bytes.truncate(page_bytes.len() & !3);
            if page_bytes.len() < (pc - page) as usize + 4 {
                return Ok(None);
            }
            let initial = Source::new(Isa::A64, page, page_bytes).expect("aligned A64 page prefix");
            match self.source_block(pc, initial, target) {
                Ok(Some(block)) => block,
                Ok(None) => return Ok(None),
                Err(Error::Decode(_)) => return Ok(None),
                Err(Error::Read(error)) => return Err(error),
            }
        } else {
            let source = Source::new(isa, pc, &bytes[..usize::from(instruction.length)])
                .expect("decoded guest instruction");
            Block::linear(source, target.guest_a64()).map_err(io::Error::other)?
        };
        let artifact = Compiler::compile_block_with(block, target, SoftMmuMode::SingleStep)
            .map_err(io::Error::other)?;
        if artifact.code().len() > crate::runtime::scratch::SingleStepScratch::capacity_bytes() {
            return Ok(None);
        }
        Ok(Some(artifact))
    }

    /// 每批在同一个 AS 锁下重读实际请求页，不跨洞、不拼接旧快照。
    pub(super) fn source_block(
        &self,
        entry: u64,
        source: Source,
        target: Target,
    ) -> Result<Option<Block>, Error> {
        let features = target.guest_a64();
        let isa = source.isa();
        let missing = match Block::scan(entry, source, features)? {
            Scan::Complete(block) => return Ok(Some(block)),
            Scan::More { pc } => pc,
        };
        let page = |pc| pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        let mut requested = BTreeSet::from([page(entry), page(missing)]);
        loop {
            let fresh = {
                let space = self.space.lock().expect("hosted address space poisoned");
                Self::read_source_pages(&space, entry, &requested, isa)?
            };
            let Some(fresh) = fresh else { return Ok(None) };
            let block = Block::partial(entry, fresh, features)?;
            let previous = requested.len();
            requested.extend(block.deferred().iter().copied().map(page));
            if requested.len() == previous {
                return Ok(Some(block));
            }
        }
    }

    fn read_source_pages(
        space: &AddressSpace,
        entry: u64,
        requested: &BTreeSet<u64>,
        isa: Isa,
    ) -> Result<Option<Source>, Error> {
        let mut segments = Vec::new();
        let mut entry_available = false;
        for &page in requested {
            // 执行映像入口与原生 A64 代码页均不得被普通 x64 区域跨页内联。
            if space.is_execution_mapping(page)?
                || (isa == Isa::X64 && space.is_native_code(page)?)
            {
                continue;
            }
            match space.read_code(page, AddressSpace::PAGE_SIZE as usize) {
                Ok(mut bytes) => {
                    if isa == Isa::A64 {
                        // A64 只发布完整指令；x64 保留页尾的全部真实字节。
                        bytes.truncate(bytes.len() & !3);
                    }
                    let instruction_bytes = if isa == Isa::A64 { 4 } else { 1 };
                    if !bytes.is_empty() {
                        entry_available |=
                            page <= entry && page + bytes.len() as u64 >= entry + instruction_bytes;
                        segments.push((page, Arc::from(bytes)));
                    }
                }
                Err(error)
                    if matches!(error.raw_os_error(), Some(libc::EFAULT | libc::EACCES))
                        || (error.raw_os_error().is_none()
                            && error.kind() == io::ErrorKind::Unsupported) => {}
                Err(error) => return Err(Error::Read(error)),
            }
        }
        if !entry_available {
            return Ok(None);
        }
        Ok(Some(
            Source::from_segments(isa, segments).expect("ordered guest page prefixes"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::A64Features;

    #[test]
    fn single_step_a64_exclusive_region_scans_full_closed_block_within_scratch() {
        let features = A64Features::new(false, false);
        let target = Target::new(features, features).unwrap();
        let words: [u32; 5] = [
            0x885f_fc40, // ldaxr w0, [x2]
            0x6b01_001f, // cmp w0, w1
            0x5400_0041, // b.ne +8
            0x8803_fc44, // stlxr w3, w4, [x2]
            0xd65f_03c0, // ret
        ];
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
        let Scan::Complete(block) = Block::scan(0x1000, source, features).unwrap() else {
            panic!("closed exclusive block must scan completely");
        };
        let artifact =
            Compiler::compile_block_with(block, target, SoftMmuMode::SingleStep).unwrap();
        assert!(artifact.has_a64_exclusive());
        assert!(artifact.has_soft_mmu());
        assert!(
            artifact.code().len() <= crate::runtime::scratch::SingleStepScratch::capacity_bytes()
        );
    }
}
