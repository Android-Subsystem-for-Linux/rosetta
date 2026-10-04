//! 精确源码校验的纯批处理。一次扫描内每个逻辑页只读取一次,
//! 不以 hash 相等替代逐字比较,也不在 guest 访存热路径加检查。
#![forbid(unsafe_code)]
use crate::abi::GuestPc;
use std::collections::{BTreeMap, BTreeSet};

const WORDS_PER_PAGE: usize = 4096 / 4;

/// 冷保护操作使用完整页面范围。零长度必须为空,地址溢出不能
/// 饱和后误变成另一片范围;生成的 guest 访存不经过此检查。
pub(crate) fn page_range(start: u64, bytes: u64) -> Option<std::ops::Range<u64>> {
    if bytes == 0 { return Some(start & !4095..start & !4095); }
    let end = start.checked_add(bytes)?;
    let rounded = if end & 4095 == 0 { end } else { end.checked_add(4095)? & !4095 };
    Some(start & !4095..rounded)
}

pub(crate) fn changed<'a, E>(
    snapshots: impl IntoIterator<Item = (GuestPc, &'a [u32])>,
    mut read_page: impl FnMut(GuestPc) -> Result<Option<Vec<u32>>, E>,
) -> Result<Vec<(u64, u64)>, E> {
    let mut pages = BTreeMap::new();
    let mut changed = BTreeSet::new();
    for (pc, words) in snapshots {
        let mut compared = 0;
        while compared < words.len() {
            let address = pc.0.wrapping_add(compared as u64 * 4);
            let page = address & !4095;
            let offset = ((address & 4095) / 4) as usize;
            let count = (words.len() - compared).min(WORDS_PER_PAGE - offset);
            if let std::collections::btree_map::Entry::Vacant(entry) = pages.entry(page) {
                entry.insert(read_page(GuestPc(page))?);
            }
            let actual = pages[&page].as_ref().and_then(|page: &Vec<u32>| page.get(offset..offset + count));
            if actual != Some(&words[compared..compared + count]) {
                changed.insert((pc.0, words.len() as u64 * 4));
                break;
            }
            compared += count;
        }
    }
    Ok(changed.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_length_does_not_touch_a_page_and_overflow_is_rejected() {
        assert_eq!(page_range(0x10001, 0), Some(0x10000..0x10000));
        assert_eq!(page_range(0x10fff, 2), Some(0x10000..0x12000));
        assert_eq!(page_range(u64::MAX - 1, 8), None);
        assert_eq!(page_range(0x10000, 4096), Some(0x10000..0x11000));
    }

    #[test]
    fn one_read_covers_many_blocks_and_does_not_compare_unrelated_bytes() {
        let mut page = vec![0u32; WORDS_PER_PAGE];
        page[0..2].copy_from_slice(&[1, 2]);
        page[16] = 3;
        page[100] = 0xdeadbeef; // 未使用的页内数据不属于这两个源码范围。
        let mut reads = 0;
        let result = changed(
            [(GuestPc(0x10000), &[1, 2][..]), (GuestPc(0x10040), &[3][..])],
            |_| { reads += 1; Ok::<_, ()>(Some(page.clone())) },
        ).unwrap();
        assert!(result.is_empty());
        assert_eq!(reads, 1);
    }

    #[test]
    fn cross_page_change_invalidates_the_whole_source_range() {
        let mut reads = Vec::new();
        let result = changed([(GuestPc(0x10ffc), &[1, 2][..])], |pc| {
            reads.push(pc.0);
            let mut page = vec![0u32; WORDS_PER_PAGE];
            if pc.0 == 0x10000 { page[WORDS_PER_PAGE - 1] = 1; }
            else { page[0] = 7; }
            Ok::<_, ()>(Some(page))
        }).unwrap();
        assert_eq!(result, vec![(0x10ffc, 8)]);
        assert_eq!(reads, vec![0x10000, 0x11000]);
    }

    #[test]
    fn absent_or_short_pages_are_changes_and_io_errors_propagate() {
        for page in [None, Some(vec![1])] {
            let result = changed([(GuestPc(0x10000), &[1, 2][..])], |_| Ok::<_, ()>(page.clone())).unwrap();
            assert_eq!(result, vec![(0x10000, 8)]);
        }
        assert_eq!(changed([(GuestPc(0x10000), &[1][..])], |_| Err::<Option<Vec<u32>>, _>(7)), Err(7));
    }

    #[test]
    fn identical_contract_ranges_only_request_one_invalidation() {
        let result = changed(
            [(GuestPc(0x10000), &[1][..]), (GuestPc(0x10000), &[1][..])],
            |_| Ok::<_, ()>(Some(vec![2; WORDS_PER_PAGE])),
        ).unwrap();
        assert_eq!(result, vec![(0x10000, 4)]);
    }
}
