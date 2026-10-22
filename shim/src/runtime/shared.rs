//! 协议视图共用的真实映射校验；不拥有区域、不创建 payload 引用。
use super::{files::FileResource, memory::AddressSpace};
use std::{io, ops::Range, ptr::NonNull};

/// 协议字节范围所覆盖的完整 ABI 页；空/反向及向上取整溢出都报错。
pub(super) fn pages(range: Range<u64>) -> io::Result<Range<u64>> {
    if range.start >= range.end {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let mask = AddressSpace::PAGE_SIZE - 1;
    let end = range
        .end
        .checked_add(mask)
        .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
    Ok((range.start & !mask)..(end & !mask))
}

pub(super) fn mapping(
    space: &AddressSpace,
    range: Range<u64>,
    file: &FileResource,
    offset: Option<u64>,
    protection: i32,
) -> io::Result<NonNull<u8>> {
    let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
    let length = range
        .end
        .checked_sub(range.start)
        .filter(|n| *n != 0)
        .ok_or_else(invalid)?;
    let first = space.mapping(range.start)?.ok_or_else(invalid)?;
    let actual = first
        .offset
        .checked_add(range.start - first.range.start)
        .ok_or_else(invalid)?;
    let offset = offset.unwrap_or(actual);
    let limit = offset.checked_add(length).ok_or_else(invalid)?;
    let stat = rustix::fs::fstat(file.file())?;
    if stat.st_size < 0 || (stat.st_size as u64) < limit {
        return Err(invalid());
    }
    let mut next = range.start;
    while next < range.end {
        let entry = space.mapping(next)?.ok_or_else(invalid)?;
        if entry.protection != protection
            || entry.flags & (libc::MAP_SHARED | libc::MAP_PRIVATE) != libc::MAP_SHARED
            || entry.flags & libc::MAP_ANONYMOUS != 0
            || entry
                .resource
                .is_none_or(|actual| actual.identity() != file.identity())
            || entry.offset.checked_add(next - entry.range.start)
                != offset.checked_add(next - range.start)
        {
            return Err(invalid());
        }
        next = entry.range.end.min(range.end);
    }
    NonNull::new(space.host_address(range.start, length)? as *mut u8).ok_or_else(invalid)
}

/// 首段的线性 backing 范围，仅用于已通过 mapping 校验的稳定协议视图。
/// 本身不证明整段来源连续，也不创建或拥有映射。
pub(super) fn source_range(
    space: &AddressSpace,
    range: Range<u64>,
) -> io::Result<((u64, u64), Range<u64>)> {
    let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
    let entry = space.mapping(range.start)?.ok_or_else(invalid)?;
    let resource = entry.resource.ok_or_else(invalid)?;
    let start = entry
        .offset
        .checked_add(range.start - entry.range.start)
        .ok_or_else(invalid)?;
    let length = range.end.checked_sub(range.start).ok_or_else(invalid)?;
    Ok((
        resource.identity(),
        start..start.checked_add(length).ok_or_else(invalid)?,
    ))
}
