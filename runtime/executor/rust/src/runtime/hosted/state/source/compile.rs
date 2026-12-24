use super::*;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Read(#[from] io::Error),
}

impl State {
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
