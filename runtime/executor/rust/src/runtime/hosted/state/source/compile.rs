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

pub(super) enum SingleStep {
    Ready(Arc<Executable>),
    Full,
    Unsupported,
    Fallback,
}

pub(in crate::runtime::hosted) enum SingleStepArtifact {
    Compiled(Box<Artifact>),
    Unsupported,
    Fallback,
}

impl State {
    /// 提取 x86/x64 多指令块的入口单指令原始字节（栈上零分配），供 `CompileError::Unsupported`
    /// 退化为单指令 `Block::linear` 重试使用。
    fn single_entry_bytes(block: &Block) -> Option<([u8; 15], usize)> {
        if !block.source().isa().is_x86_family() || block.instructions().len() <= 1 {
            return None;
        }
        let pc = block.entry();
        let len = usize::from(
            block
                .instructions()
                .iter()
                .find(|insn| insn.pc == pc)?
                .length,
        );
        let bytes = block.source().bytes_at(pc)?;
        if len == 0 || len > 15 || bytes.len() < len {
            return None;
        }
        let mut buf = [0u8; 15];
        buf[..len].copy_from_slice(&bytes[..len]);
        Some((buf, len))
    }

    /// 翻译 `block`；若 x86/x64 多指令块遇到 `CompileError::Unsupported`，自动退化为仅含
    /// `block.entry()` 的单指令 `Block::linear`（不写持久缓存）重试，使分支跳过的未实现指令
    /// 正常推进、真正到达未实现指令时返回 `Ok(None)` 交付 `ExecutionExit::Unsupported`。
    pub(super) fn translate_with_x86_fallback(
        &self,
        block: Block,
        target: Target,
        persistent: bool,
        mut plans: impl FnMut(&Source) -> (Option<crate::soft_mmu::SoftMmuPlan>, Option<BTreeSet<u64>>),
    ) -> io::Result<Option<Prepared>> {
        let isa = block.source().isa();
        let entry_pc = block.entry();
        let fallback_entry = Self::single_entry_bytes(&block);
        let (plan, tso_unaligned) = plans(block.source());
        let mode = plan
            .as_ref()
            .map_or(SoftMmuMode::Direct, SoftMmuMode::Deopt);
        let persistent = persistent
            && mode.is_direct()
            && tso_unaligned.is_none()
            && block.source().reads().is_empty();
        match self.translator.translate_with_mode(
            block,
            target,
            persistent,
            mode,
            tso_unaligned.as_ref(),
        ) {
            Ok(prepared) => Ok(Some(prepared)),
            Err(TranslateError::Unsupported(_)) if isa.is_x86_family() => {
                let Some((bytes, len)) = fallback_entry else {
                    return Ok(None);
                };
                let single_source = Source::new(isa, entry_pc, &bytes[..len])
                    .expect("decoded single x86 instruction");
                let single_block = match Block::linear(single_source, target.guest_a64()) {
                    Ok(block) => block,
                    Err(DecodeError::Unsupported { .. }) => return Ok(None),
                    Err(error) => return Err(io::Error::other(error)),
                };
                let (single_plan, single_tso) = plans(single_block.source());
                let single_mode = single_plan
                    .as_ref()
                    .map_or(SoftMmuMode::Direct, SoftMmuMode::Deopt);
                match self.translator.translate_with_mode(
                    single_block,
                    target,
                    false,
                    single_mode,
                    single_tso.as_ref(),
                ) {
                    Ok(prepared) => Ok(Some(prepared)),
                    Err(TranslateError::Unsupported(_)) => Ok(None),
                    Err(error) => Err(error.into_io()),
                }
            }
            Err(error) => Err(error.into_io()),
        }
    }

    /// 按指令最大长度读取单步源码字节；x86/x64 跨页边界时避开执行映像与原生 A64 代码页。
    fn read_single_step_bytes(
        space: &AddressSpace,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Option<Vec<u8>>> {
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
        Ok(space.read_code(pc, longest).ok())
    }

    /// 按当前字节只译一条指令，执行一次即弃，不准入原生索引；本条写入
    /// 本页后续字节或写保护数据页时，下一条从分派器按新字节译码。
    pub(super) fn single_step(
        space: &AddressSpace,
        code: &mut Code,
        pc: u64,
        isa: Isa,
    ) -> io::Result<SingleStep> {
        let Some(bytes) = Self::read_single_step_bytes(space, pc, isa)? else {
            return Ok(SingleStep::Fallback);
        };
        let instruction = match crate::frontend::decode(isa, &bytes, pc, code.target.guest_a64()) {
            Ok(instruction) => instruction,
            Err(DecodeError::Unsupported { .. }) if isa.is_x86_family() => {
                return Ok(SingleStep::Unsupported);
            }
            Err(_) => return Ok(SingleStep::Fallback),
        };
        let source = Source::new(isa, pc, &bytes[..usize::from(instruction.length)])
            .expect("decoded guest instruction");
        match code.publish_transient(source) {
            Ok(executable) => Ok(SingleStep::Ready(executable)),
            Err(TranslateError::Unsupported(_)) if isa.is_x86_family() => {
                Ok(SingleStep::Unsupported)
            }
            Err(TranslateError::Io(error))
                if error.kind() == io::ErrorKind::OutOfMemory && !code.is_empty() =>
            {
                Ok(SingleStep::Full)
            }
            Err(error) => Err(error.into_io()),
        }
    }

    /// 16 KiB 宿主 Mixed 页单步编译：普通指令仅读 1 条按 `SoftMmuMode::SingleStep` 锁外编译；
    /// 若入口为 A64 `LDXR`/`LDAXR`/`LDXP`/`LDAXP`（如 `AliasBusRetry` 命中独占载入），则扫描完整
    /// 闭合独占区并校核是否可容纳于每线程暂存页，避免 `Block::linear` 触发 4 字节跨度预算错误。
    pub(in crate::runtime::hosted) fn compile_single_step_soft_mmu(
        &self,
        pc: u64,
        isa: Isa,
    ) -> io::Result<SingleStepArtifact> {
        let (target, tso_unaligned) = {
            let code = self.code.lock().expect("hosted code poisoned");
            let target = code.target_for(isa);
            let unaligned =
                (isa.is_x86_family() && code.is_tso_unaligned(pc)).then(|| BTreeSet::from([pc]));
            (target, unaligned)
        };
        let Some(bytes) = ({
            let space = self.space.lock().expect("hosted address space poisoned");
            Self::read_single_step_bytes(&space, pc, isa)?
        }) else {
            return Ok(SingleStepArtifact::Fallback);
        };
        let instruction = match crate::frontend::decode(isa, &bytes, pc, target.guest_a64()) {
            Ok(instruction) => instruction,
            Err(DecodeError::Unsupported { .. }) if isa.is_x86_family() => {
                return Ok(SingleStepArtifact::Unsupported);
            }
            Err(_) => return Ok(SingleStepArtifact::Fallback),
        };
        let block = if matches!(
            instruction.operation,
            Operation::ExclusiveLoad { .. } | Operation::ExclusiveLoadPair { .. }
        ) {
            let page = pc & !(AddressSpace::PAGE_SIZE - 1);
            let mut page_bytes = {
                let space = self.space.lock().expect("hosted address space poisoned");
                let Ok(bytes) = space.read_code(page, AddressSpace::PAGE_SIZE as usize) else {
                    return Ok(SingleStepArtifact::Fallback);
                };
                bytes
            };
            page_bytes.truncate(page_bytes.len() & !3);
            if page_bytes.len() < (pc - page) as usize + 4 {
                return Ok(SingleStepArtifact::Fallback);
            }
            let initial = Source::new(Isa::A64, page, page_bytes).expect("aligned A64 page prefix");
            match self.source_block(pc, initial, target) {
                Ok(Some(block)) => block,
                Ok(None) | Err(Error::Decode(_)) => return Ok(SingleStepArtifact::Fallback),
                Err(Error::Read(error)) => return Err(error),
            }
        } else {
            let source = Source::new(isa, pc, &bytes[..usize::from(instruction.length)])
                .expect("decoded guest instruction");
            match Block::linear(source, target.guest_a64()) {
                Ok(block) => block,
                Err(DecodeError::Unsupported { .. }) if isa.is_x86_family() => {
                    return Ok(SingleStepArtifact::Unsupported);
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        };
        let artifact = match Compiler::compile_block_with_tso(
            block,
            target,
            SoftMmuMode::SingleStep,
            tso_unaligned.as_ref(),
        ) {
            Ok(artifact) => artifact,
            Err(CompileError::Unsupported(_)) if isa.is_x86_family() => {
                return Ok(SingleStepArtifact::Unsupported);
            }
            Err(error) => return Err(io::Error::other(error)),
        };
        if artifact.code().len() > crate::runtime::scratch::SingleStepScratch::capacity_bytes() {
            return Ok(SingleStepArtifact::Fallback);
        }
        Ok(SingleStepArtifact::Compiled(Box::new(artifact)))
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
