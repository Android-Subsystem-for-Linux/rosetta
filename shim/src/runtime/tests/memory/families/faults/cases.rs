//! 保护页第一项内部、第二项起点与内部的确定性输入。
use super::*;

pub(super) fn cases(page: usize) -> Vec<(Case, Frame)> {
    let mut cases = Vec::new();
    for access in [Access::Load, Access::Store] {
        for size in [0, 2] {
            for mode in 1..=3 {
                cases.push(Case::pair(false, size, access, [16, 17], 28, mode));
                cases.push(Case::pair(false, size, access, [18, 27], 31, mode));
                if access == Access::Load {
                    // Rn 在最终机器码中改为 x16，故障时仍须恢复原 guest base。
                    cases.push(Case::pair(false, size, access, [0, 1], 0, mode));
                    cases.push(Case::pair(false, size, access, [1, 0], 0, mode));
                }
            }
        }
        for size in 0..=2 {
            for mode in 1..=3 {
                cases.push(Case::pair(true, size, access, [31, 0], 28, mode));
            }
        }
        for size in 0..=4 {
            cases.extend([
                Case::simd_single(size, access, 31, 28, 3),
                Case::simd_single(size, access, 0, 31, 1),
                Case::simd_index(size, access, 31, 27, 28, 6, true),
            ]);
        }
    }
    cases.push(Case::pair(false, 1, Access::Load, [16, 17], 28, 3));
    cases.push(Case::pair(false, 1, Access::Load, [0, 1], 0, 2));
    for size in 0..=2 {
        cases.push(Case::simd_literal(size, 31));
    }
    cases
        .into_iter()
        .flat_map(|case| {
            let pair = case.payload.registers().len() == 2;
            let distances = if case.address.base() == Some(31) || case.bytes == 1 {
                vec![0]
            } else if pair {
                vec![case.bytes, case.bytes / 2, case.bytes + case.bytes / 2]
            } else {
                vec![case.bytes / 2]
            };
            distances.into_iter().map(move |distance| {
                let mut case = case;
                let mut state = before(&case);
                let mut effective = page - distance;
                if let Addressing::Literal(_) = case.address {
                    effective = if case.bytes == 4 {
                        page
                    } else {
                        effective & !3
                    };
                    let relative = effective as i64 - PC as i64;
                    case.word =
                        (case.word & !(0x7ffff << 5)) | ((((relative / 4) as u32) & 0x7ffff) << 5);
                    case.address = Addressing::Literal(effective);
                } else {
                    let displacement = case.effective(&state) as i64 - 512;
                    set_base(
                        &mut state,
                        case.address.base().unwrap(),
                        (effective as i64 - displacement) as u64,
                    );
                }
                (case, state)
            })
        })
        .collect()
}
