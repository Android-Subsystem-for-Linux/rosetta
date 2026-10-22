//! 已发布协议视图的映射性质；直到本地址空间退役，不允许原生编辑。
use super::*;

impl AddressSpace {
    /// 完整验证所有页范围后才标记，不建立新映射、owner 或热路径锁。
    /// 只固定 stub 内完整映射的整页；AS 所有者仍须活到全部读者退出，
    /// 来源文件仍须由既定 Sentry 契约保证不截短。重复固定合法页是幂等的。
    pub(in crate::runtime) fn pin_protocol(&mut self, pages: &[Range<u64>]) -> io::Result<()> {
        self.live()?;
        if pages.is_empty() {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        for page in pages {
            let length = page
                .end
                .checked_sub(page.start)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
            Self::range(page.start, length)?;
            if !self.select(page.start, length)?.0 {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            let mut next = page.start;
            let ledger = self.ledger.as_ref().expect("live ledger");
            while next < page.end {
                let (_, entry) = ledger
                    .get(next)
                    .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
                next = entry.end.min(page.end);
            }
        }
        let ledger = self.ledger.as_mut().expect("live ledger");
        for page in pages {
            // 上面已验证非空/整页范围；编辑仅分裂和保留已有偏移，没有
            // 后续原生失败或新的映射来源，不能在半固定状态上返回错误。
            ledger
                .pin_protocol(page.clone())
                .expect("validated protocol pages");
        }
        Ok(())
    }

    pub(super) fn ensure_not_protocol(&self, range: Range<u64>) -> io::Result<()> {
        self.live()?;
        // 协议页只能固定在 stub；普通 guest 编辑无需检索区间簿。
        if range.end <= self.stub_start {
            return Ok(());
        }
        if self
            .ledger
            .as_ref()
            .expect("live ledger")
            .protocol_overlaps(range)
        {
            Err(io::Error::from_raw_os_error(libc::EBUSY))
        } else {
            Ok(())
        }
    }
}
