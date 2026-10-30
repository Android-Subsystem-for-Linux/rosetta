//! x87 比较条件、NaN 无效异常与弹栈的完整现场验证。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, after, execute, input, pop, set_slot};

fn is_nan(high: u64, low: u64) -> bool {
    high & 0x7fff == 0x7fff && low & 0x7fff_ffff_ffff_ffff != 0
}

fn condition(left: (u64, u64), right: (u64, u64)) -> u8 {
    let (left_low, left_high) = left;
    let (right_low, right_high) = right;
    if is_nan(left_high, left_low) || is_nan(right_high, right_low) {
        return 3;
    }
    let left_zero = left_high & 0x7fff == 0 && left_low == 0;
    let right_zero = right_high & 0x7fff == 0 && right_low == 0;
    if left_zero && right_zero {
        return 2;
    }
    if left_high & 0x8000 != right_high & 0x8000 {
        return u8::from(left_high & 0x8000 != 0);
    }
    let left_magnitude = (left_high & 0x7fff, left_low);
    let right_magnitude = (right_high & 0x7fff, right_low);
    if left_magnitude == right_magnitude {
        2
    } else if (left_magnitude > right_magnitude) == (left_high & 0x8000 == 0) {
        0
    } else {
        1
    }
}

fn pending(left: (u64, u64), right: (u64, u64), ordered: bool) -> u64 {
    let nan = is_nan(left.1, left.0) || is_nan(right.1, right.0);
    if !nan {
        0
    } else if ordered {
        1
    } else {
        let signaling =
            |value: (u64, u64)| is_nan(value.1, value.0) && value.0 & (1_u64 << 62) == 0;
        u64::from(signaling(left) || signaling(right))
    }
}

fn tag(low: u64, high: u64) -> u64 {
    if high & 0x7fff == 0 {
        if low == 0 { 1 } else { 2 }
    } else if high & 0x7fff == 0x7fff {
        2
    } else {
        0
    }
}

fn values() -> [((u64, u64), (u64, u64)); 10] {
    [
        (
            (0xc000_0000_0000_0000, 0x3fff),
            (0x8000_0000_0000_0000, 0x3fff),
        ),
        (
            (0x8000_0000_0000_0000, 0x3fff),
            (0xc000_0000_0000_0000, 0x3fff),
        ),
        (
            (0xc000_0000_0000_0000, 0x3fff),
            (0xc000_0000_0000_0000, 0x3fff),
        ),
        (
            (0xc000_0000_0000_0000, 0xbfff),
            (0x8000_0000_0000_0000, 0xbfff),
        ),
        (
            (0x8000_0000_0000_0000, 0xbfff),
            (0xc000_0000_0000_0000, 0xbfff),
        ),
        ((0, 0), (0, 0x8000)),
        ((1, 0), (0, 0)),
        (
            (0x8000_0000_0000_0000, 0x7fff),
            (0x8000_0000_0000_0000, 0x3fff),
        ),
        (
            (0xc000_0000_0000_0001, 0x7fff),
            (0x8000_0000_0000_0000, 0x3fff),
        ),
        (
            (0x8000_0000_0000_0001, 0x7fff),
            (0x8000_0000_0000_0000, 0x3fff),
        ),
    ]
}

fn initial(fixture: &Fixture, left: (u64, u64), right: (u64, u64)) -> crate::state::Frame {
    let mut before = input(fixture);
    set_slot(&mut before, 0, left.0, left.1, tag(left.0, left.1));
    set_slot(&mut before, 1, right.0, right.1, tag(right.0, right.1));
    before
}

#[test]
fn rflags_comparisons_cover_order_nan_and_pop() {
    for (left, right) in values() {
        for (ordered, pops) in [(true, 0), (true, 1), (false, 0), (false, 1)] {
            let mut fixture = Fixture::new(CAPACITY);
            let before = initial(&fixture, left, right);
            let bytes = match (ordered, pops) {
                (true, 0) => &[0xdb, 0xf1][..],
                (true, 1) => &[0xdf, 0xf1][..],
                (false, 0) => &[0xdb, 0xe9][..],
                (false, 1) => &[0xdf, 0xe9][..],
                _ => unreachable!("compare form"),
            };
            let actual = execute(&mut fixture, bytes, &before);
            let mut expected = after(&before, 2);
            let condition = condition(left, right);
            expected.flags = (before.flags & !0x45)
                | match condition {
                    0 => 0,
                    1 => 1,
                    2 => 0x40,
                    _ => 0x45,
                };
            expected.deferred = [0; 4];
            expected.x87_status |= pending(left, right, ordered) << 16;
            if pops == 1 {
                pop(&mut expected);
            }
            assert_eq!(actual, expected, "ordered={ordered} pop={pops}");
        }
    }
}

#[test]
fn status_comparison_sets_c0_c2_c3_and_pops_twice() {
    for (left, right) in values() {
        let mut fixture = Fixture::new(CAPACITY);
        let before = initial(&fixture, left, right);
        let actual = execute(&mut fixture, &[0xda, 0xe9], &before);
        let mut expected = after(&before, 2);
        expected.x87_status |= pending(left, right, false) << 16;
        expected.x87_status = (expected.x87_status & !0x4500_0000)
            | match condition(left, right) {
                0 => 0,
                1 => 1 << 24,
                2 => 1 << 30,
                _ => 0x4500_0000,
            };
        pop(&mut expected);
        pop(&mut expected);
        assert_eq!(actual, expected);
    }
}
