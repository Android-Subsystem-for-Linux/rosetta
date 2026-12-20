use super::Reservation;
use rustix::mm::{MapFlags, ProtFlags, mmap_anonymous, munmap};
use std::io;

impl Reservation {
    /// 单次 NOREPLACE 重新取得已丢失的预留范围，成功只证明当前重新持有
    /// 该段 PROT_NONE 地址；旧文件映射、私有脏页和 guest 内容不会恢复。
    /// 已存在的任何映射都可能返回 EEXIST，不能由该错误推断其所有者。
    ///
    /// 此方法不会解除此前 unsafe 固定映射失败的调用方义务。调用方仍须
    /// 用 ManuallyDrop 等方式阻止对所有权不明区间的析构，且仅在完整受损
    /// 范围重新取得、其余范围所有权也有依据时，才能重新允许总区间 Drop。
    /// 原生错误原样返回；不覆盖现有映射，也不以 MAP_FIXED 降级。
    pub fn reacquire(&mut self, offset: usize, length: usize) -> io::Result<()> {
        let address = self.address(offset);
        let flags = MapFlags::PRIVATE
            | MapFlags::NORESERVE
            | MapFlags::from_bits_retain(linux_raw_sys::general::MAP_FIXED_NOREPLACE);
        // SAFETY: `MAP_FIXED_NOREPLACE` 不覆盖既有映射，且 `PROT_NONE` 匿名映射不构造 Rust 引用。
        let result = unsafe { mmap_anonymous(address, length, ProtFlags::empty(), flags) }?;
        if result == address {
            return Ok(());
        }
        // 旧内核可能忽略 NOREPLACE 并把 address 当 hint；只释放本次
        // 新返回的映射，绝不因地址不符而覆盖或解除目标范围。
        // SAFETY: `result` 与 `length` 来自上方刚成功的匿名 `mmap`。
        unsafe { munmap(result, length) }?;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "MAP_FIXED_NOREPLACE did not preserve the requested address",
        ))
    }
}
