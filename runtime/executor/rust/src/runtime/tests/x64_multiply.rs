//! 整数乘法的完整积、双目的、延迟条件与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::{legacy, legacy_imm, modrm, unary_group},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::MultiplyKind;

const PC: u64 = 0x3800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x4000;
const DATA: u64 = 0x1122_3344_5566_7788;
const SOURCE: u64 = 0xdead_beef;
const RIGHT: u64 = 0x8000_0000_0000_0001;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    0x7f,
    0x80,
    0x7fff_ffff,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

#[derive(Clone, Copy, Debug)]
struct Product {
    high: u64,
    low: u64,
    flags: u64,
}

fn signed(value: u64, bits: usize) -> i128 {
    let sign = 1u64 << (bits - 1);
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    i128::from((((value & mask) ^ sign).wrapping_sub(sign)) as i64)
}

fn multiply(kind: MultiplyKind, width: usize, left: u64, right: u64, flags: u64) -> Product {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let (high, low, overflow) = match kind {
        MultiplyKind::Unsigned => {
            let full = (u128::from(left) & mask) * (u128::from(right) & mask);
            let high = (full >> bits) as u64;
            (high, (full & mask) as u64, high != 0)
        }
        MultiplyKind::Signed => {
            let full = signed(left, bits) * signed(right, bits);
            let high = (full >> bits) as u64;
            let low = (full as u128 & mask) as u64;
            (high, low, full != signed(low, bits))
        }
    };
    let sign = 1u64 << (bits - 1);
    let mut flags = flags & !0x8d5;
    flags |= u64::from(overflow)
        | (u64::from(overflow) << 11)
        | (u64::from(low == 0) << 6)
        | (u64::from(low & sign != 0) << 7)
        | (u64::from((low as u8).count_ones().is_multiple_of(2)) << 2);
    Product { high, low, flags }
}

fn apply_product(state: &mut Frame, product: Product, width: usize) {
    if width == 1 {
        write_width(state, 0, product.low | product.high.wrapping_shl(8), 2);
    } else {
        write_width(state, 0, product.low, width);
        write_width(state, 2, product.high, width);
    }
    state.flags = product.flags;
    state.deferred = [0; 4];
}

fn single(kind: MultiplyKind, width: usize, memory: bool) -> Vec<u8> {
    let ext = if kind == MultiplyKind::Unsigned { 4 } else { 5 };
    unary_group(false, false, width, ext, if memory { 1 } else { 3 }, memory)
}

fn explicit(width: usize, memory: bool, immediate: Option<i8>) -> Vec<u8> {
    let rm = modrm(0, if memory { 1 } else { 3 }, memory);
    if let Some(immediate) = immediate {
        legacy_imm(false, width, &[0x6b], rm, &[immediate as u8])
    } else {
        legacy(false, width, &[0x0f, 0xaf], rm)
    }
}

#[test]
fn single_operand_forms_commit_full_products() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = single(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for &left in VALUES {
                for &right in VALUES {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = right;
                    before.gpr[2] = DATA;
                    before.gpr[3] = left;
                    before.flags = 0xed7;
                    let product = multiply(kind, width, left, right, before.flags);
                    let mut after = before.clone();
                    apply_product(&mut after, product, width);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} right={right:#x}"
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "{kind:?} width={width} left={left:#x} right={right:#x}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 single-operand multiplies: {count} full Frame cases");
}

#[test]
fn two_and_three_operand_forms_only_write_the_explicit_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for immediate in [None, Some(-2)] {
            let bytes = explicit(width, false, immediate);
            let code = fixture.code(PC, &bytes);
            for &left in VALUES {
                for &source in VALUES {
                    let right = immediate.map_or(source, |value| value as i64 as u64);
                    let multiplicand = if immediate.is_some() { source } else { left };
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = if immediate.is_some() { DATA } else { left };
                    before.gpr[2] = DATA;
                    before.gpr[3] = source;
                    before.flags = 0xed7;
                    let product = multiply(
                        MultiplyKind::Signed,
                        width,
                        multiplicand,
                        right,
                        before.flags,
                    );
                    let mut after = before.clone();
                    write_width(&mut after, 0, product.low, width);
                    after.flags = product.flags;
                    after.deferred = [0; 4];
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "width={width} immediate={immediate:?} left={left:#x} source={source:#x}"
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "width={width} immediate={immediate:?} left={left:#x} source={source:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_sources_supply_fresh_products_without_becoming_destinations() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = single(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = RIGHT;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = DATA;
                before.flags = 0xed7;
                let product = multiply(kind, width, source, RIGHT, before.flags);
                let mut after = before.clone();
                apply_product(&mut after, product, width);
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(
                    state,
                    finish(after, PC, bytes.len()),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
    for width in [2, 4, 8] {
        for immediate in [None, Some(-2)] {
            let bytes = explicit(width, true, immediate);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = DATA;
                before.flags = 0xed7;
                let right = immediate.map_or(source, |value| value as i64 as u64);
                let multiplicand = if immediate.is_some() { source } else { DATA };
                let product = multiply(
                    MultiplyKind::Signed,
                    width,
                    multiplicand,
                    right,
                    before.flags,
                );
                let mut after = before.clone();
                write_width(&mut after, 0, product.low, width);
                after.flags = product.flags;
                after.deferred = [0; 4];
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} immediate={immediate:?} source={source:#x}"
                );
                assert_eq!(state, finish(after, PC, bytes.len()));
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_condition_consumes_the_multiply_record() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            for code_cc in 0..16 {
                let mut bytes = single(kind, width, false);
                bytes.extend([0x0f, 0x90 | code_cc, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for &left in VALUES {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = RIGHT;
                    before.gpr[2] = DATA;
                    before.gpr[3] = left;
                    before.flags = 0xed7;
                    let product = multiply(kind, width, left, RIGHT, before.flags);
                    let mut after = before.clone();
                    apply_product(&mut after, product, width);
                    write_width(
                        &mut after,
                        2,
                        u64::from(condition(product.flags, code_cc)),
                        1,
                    );
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} condition={code_cc}"
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "{kind:?} width={width} left={left:#x} condition={code_cc}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 multiply conditions: {count} full Frame cases");
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    kind: MultiplyKind,
    width: usize,
    implicit: bool,
    memory: bool,
    immediate: Option<i8>,
}

const CASES: [Case; 6] = [
    Case {
        name: "implicit-double",
        bytes: &[0x48, 0xf7, 0xe3],
        kind: MultiplyKind::Unsigned,
        width: 8,
        implicit: true,
        memory: false,
        immediate: None,
    },
    Case {
        name: "implicit-byte-signed",
        bytes: &[0xf6, 0xeb],
        kind: MultiplyKind::Signed,
        width: 1,
        implicit: true,
        memory: false,
        immediate: None,
    },
    Case {
        name: "explicit-two",
        bytes: &[0x0f, 0xaf, 0xc3],
        kind: MultiplyKind::Signed,
        width: 4,
        implicit: false,
        memory: false,
        immediate: None,
    },
    Case {
        name: "explicit-three",
        bytes: &[0x66, 0x6b, 0xc3, 0xfe],
        kind: MultiplyKind::Signed,
        width: 2,
        implicit: false,
        memory: false,
        immediate: Some(-2),
    },
    Case {
        name: "implicit-memory",
        bytes: &[0x48, 0xf7, 0x21],
        kind: MultiplyKind::Unsigned,
        width: 8,
        implicit: true,
        memory: true,
        immediate: None,
    },
    Case {
        name: "explicit-memory",
        bytes: &[0x0f, 0xaf, 0x01],
        kind: MultiplyKind::Signed,
        width: 4,
        implicit: false,
        memory: true,
        immediate: None,
    },
];

fn prepare_source(fixture: &mut Fixture, case: Case, source: u64) -> BoundarySnapshot {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if case.implicit { RIGHT } else { DATA };
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = SOURCE;
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, source, case.width);
    }
    fixture.write_bytes(0, &memory);
    let operand = if case.memory { source } else { SOURCE };
    let (left, right) = if case.implicit {
        (operand, RIGHT)
    } else if let Some(immediate) = case.immediate {
        (operand, immediate as i64 as u64)
    } else {
        (DATA, operand)
    };
    let product = multiply(case.kind, case.width, left, right, before.flags);
    let mut after = before.clone();
    if case.implicit {
        apply_product(&mut after, product, case.width);
    } else {
        write_width(&mut after, 0, product.low, case.width);
        after.flags = product.flags;
        after.deferred = [0; 4];
    }
    BoundarySnapshot::unchanged(before, finish(after, PC, case.bytes.len()), memory)
}

#[test]
fn every_reachable_multiply_word_restores_all_destinations_and_old_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural(case.name),
            |fixture| prepare_source(fixture, case, DATA),
        );
    }
    eprintln!("x64 multiply BRK captured={captured}");
}

#[test]
fn memory_source_faults_preserve_all_destinations_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES.into_iter().filter(|case| case.memory) {
        let code = fixture.code(PC, case.bytes);
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(SLOT, case.width, page, case.name),
                |fixture| {
                    let snapshot = prepare_source(fixture, case, DATA);
                    (snapshot.before, snapshot.before_memory.unwrap())
                },
                |fixture, _| {
                    let snapshot = prepare_source(fixture, case, DATA ^ 0xffff);
                    (snapshot.after, snapshot.before_memory.unwrap())
                },
            );
        }
    }
}
