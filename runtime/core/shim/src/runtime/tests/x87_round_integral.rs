//! FRNDINT 的四种舍入方向、精确整数和特殊值。
use super::x64_fixture::Fixture;
use super::x87_stack::{CAPACITY, after, execute, input, set_slot};

struct Case {
    name: &'static str,
    source: (u64, u64, u64),
    rounding: u64,
    result: (u64, u64, u64),
    pending: u64,
    rounded_up: bool,
}

fn check(case: &Case) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = input(&fixture);
    before.x87_status = (before.x87_status & !(3 << 10)) | (case.rounding << 10);
    set_slot(&mut before, 0, case.source.0, case.source.1, case.source.2);
    let actual = execute(&mut fixture, &[0xd9, 0xfc], &before);
    let mut expected = after(&before, 2);
    expected.x87_status &= !((0x20_u64 << 16) | (1 << 25));
    expected.x87_status |= (case.pending << 16) | (u64::from(case.rounded_up) << 25);
    set_slot(
        &mut expected,
        0,
        case.result.0,
        case.result.1,
        case.result.2,
    );
    assert_eq!(actual.x87, expected.x87, "{}", case.name);
    assert_eq!(actual.x87_status, expected.x87_status, "{}", case.name);
    assert_eq!(actual, expected, "{}", case.name);
}

#[test]
fn integral_rounding_covers_signs_ties_and_fractions_below_one() {
    for case in [
        Case {
            name: "1.5 nearest even",
            source: (0xc000_0000_0000_0000, 0x3fff, 0),
            rounding: 0,
            result: (0x8000_0000_0000_0000, 0x4000, 0),
            pending: 0x20,
            rounded_up: true,
        },
        Case {
            name: "2.5 nearest even",
            source: (0xa000_0000_0000_0000, 0x4000, 0),
            rounding: 0,
            result: (0x8000_0000_0000_0000, 0x4000, 0),
            pending: 0x20,
            rounded_up: false,
        },
        Case {
            name: "2.5 upward",
            source: (0xa000_0000_0000_0000, 0x4000, 0),
            rounding: 2,
            result: (0xc000_0000_0000_0000, 0x4000, 0),
            pending: 0x20,
            rounded_up: true,
        },
        Case {
            name: "-1.5 downward",
            source: (0xc000_0000_0000_0000, 0xbfff, 0),
            rounding: 1,
            result: (0x8000_0000_0000_0000, 0xc000, 0),
            pending: 0x20,
            rounded_up: true,
        },
        Case {
            name: "-1.5 upward",
            source: (0xc000_0000_0000_0000, 0xbfff, 0),
            rounding: 2,
            result: (0x8000_0000_0000_0000, 0xbfff, 0),
            pending: 0x20,
            rounded_up: false,
        },
        Case {
            name: "0.5 nearest even zero",
            source: (0x8000_0000_0000_0000, 0x3ffe, 0),
            rounding: 0,
            result: (0, 0, 1),
            pending: 0x20,
            rounded_up: false,
        },
        Case {
            name: "0.75 nearest one",
            source: (0xc000_0000_0000_0000, 0x3ffe, 0),
            rounding: 0,
            result: (0x8000_0000_0000_0000, 0x3fff, 0),
            pending: 0x20,
            rounded_up: true,
        },
        Case {
            name: "-0.5 downward",
            source: (0x8000_0000_0000_0000, 0xbffe, 0),
            rounding: 1,
            result: (0x8000_0000_0000_0000, 0xbfff, 0),
            pending: 0x20,
            rounded_up: true,
        },
        Case {
            name: "-0.75 truncate signed zero",
            source: (0xc000_0000_0000_0000, 0xbffe, 0),
            rounding: 3,
            result: (0, 0x8000, 1),
            pending: 0x20,
            rounded_up: false,
        },
        Case {
            name: "integer unchanged",
            source: (0x8000_0000_0000_0000, 0x3fff, 0),
            rounding: 0,
            result: (0x8000_0000_0000_0000, 0x3fff, 0),
            pending: 0,
            rounded_up: false,
        },
    ] {
        check(&case);
    }
}

#[test]
fn integral_rounding_preserves_special_values_and_quiets_signaling_nans() {
    for case in [
        Case {
            name: "positive infinity",
            source: (0x8000_0000_0000_0000, 0x7fff, 2),
            rounding: 0,
            result: (0x8000_0000_0000_0000, 0x7fff, 2),
            pending: 0,
            rounded_up: false,
        },
        Case {
            name: "quiet NaN",
            source: (0xc000_0000_0000_0001, 0x7fff, 2),
            rounding: 0,
            result: (0xc000_0000_0000_0001, 0x7fff, 2),
            pending: 0,
            rounded_up: false,
        },
        Case {
            name: "signaling NaN",
            source: (0x8000_0000_0000_0001, 0x7fff, 2),
            rounding: 0,
            result: (0xc000_0000_0000_0001, 0x7fff, 2),
            pending: 1,
            rounded_up: false,
        },
        Case {
            name: "negative zero",
            source: (0, 0x8000, 1),
            rounding: 2,
            result: (0, 0x8000, 1),
            pending: 0,
            rounded_up: false,
        },
    ] {
        check(&case);
    }
}
