//! x87 控制字、状态字、legacy 环境和初始化测试。
use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x3003;
const SLOT: u64 = 0x4000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 65536;

fn input(fixture: &Fixture) -> Frame {
    let mut state = fixture.state(PC, STACK);
    state.gpr[3] = SLOT;
    state.x87_status = 0x037f | (0x8400 << 16) | (0x9ce4_u64 << 32) | (0x0d8b_u64 << 48);
    state.x87_selectors = 0x1b23 | (0x2b33 << 16);
    state.x87_ip = 0x1122_3344_5566_7788;
    state.x87_dp = 0x8877_6655_4433_2211;
    state.mxcsr = 0x1fa0;
    state.q =
        core::array::from_fn(|vector| core::array::from_fn(|byte| (vector * 13 + byte) as u8));
    state.x87 = core::array::from_fn(|vector| [0xa0 + vector as u8; 16]);
    state
}

fn after(before: &Frame, length: usize) -> Frame {
    let mut after = before.clone();
    after.pc += length as u64;
    after
}

fn put(memory: &mut [u8], offset: usize, bytes: &[u8]) {
    memory[offset..offset + bytes.len()].copy_from_slice(bytes);
}

fn expected_environment(before: &Frame) -> [u8; 28] {
    let mut memory = [0xcc; 28];
    put(&mut memory, 0, &(before.x87_status as u16).to_le_bytes());
    put(
        &mut memory,
        4,
        &((before.x87_status >> 16) as u16).to_le_bytes(),
    );
    put(
        &mut memory,
        8,
        &((before.x87_status >> 32) as u16).to_le_bytes(),
    );
    put(&mut memory, 12, &(before.x87_ip as u32).to_le_bytes());
    put(
        &mut memory,
        16,
        &(before.x87_selectors as u16).to_le_bytes(),
    );
    put(
        &mut memory,
        18,
        &((before.x87_status >> 48) as u16).to_le_bytes(),
    );
    put(&mut memory, 20, &(before.x87_dp as u32).to_le_bytes());
    put(
        &mut memory,
        24,
        &((before.x87_selectors >> 16) as u16).to_le_bytes(),
    );
    memory
}

#[test]
fn control_and_status_words_have_independent_width_and_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    let before = input(&fixture);
    let store = fixture.code(PC, &[0xd9, 0x3b]);
    let mut actual = before.clone();
    fixture.write_bytes(SLOT as usize, &[0xcc; 4]);
    assert_eq!(
        fixture.execute(&store, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, after(&before, 2));
    assert_eq!(fixture.read(SLOT) as u16, before.x87_status as u16);

    let load = fixture.code(PC, &[0xd9, 0x2b]);
    fixture.write(SLOT, 0x1234);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&load, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after(&before, 2);
    expected.x87_status = (before.x87_status & !0xffff) | 0x1234;
    assert_eq!(actual, expected);

    let store = fixture.code(PC, &[0xdd, 0x3b]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&store, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, after(&before, 2));
    assert_eq!(fixture.read(SLOT) as u16, (before.x87_status >> 16) as u16);

    let store = fixture.code(PC, &[0xdf, 0xe0]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&store, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after(&before, 2);
    expected.gpr[0] = (before.gpr[0] & !0xffff) | ((before.x87_status >> 16) & 0xffff);
    assert_eq!(actual, expected);
}

#[test]
fn mxcsr_memory_access_roundtrips_and_rejects_reserved_bits_atomically() {
    let mut fixture = Fixture::new(CAPACITY);
    let before = input(&fixture);
    let store = fixture.code(PC, &[0x0f, 0xae, 0x1b]);
    fixture.write_bytes(SLOT as usize, &[0xcc; 8]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&store, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, after(&before, 3));
    let memory = &fixture.bytes()[SLOT as usize..SLOT as usize + 8];
    assert_eq!(&memory[..4], &(before.mxcsr as u32).to_le_bytes());
    assert_eq!(&memory[4..], &[0xcc; 4]);

    let value = 0x9f80_u32;
    fixture.write_bytes(SLOT as usize, &value.to_le_bytes());
    let load = fixture.code(PC, &[0x0f, 0xae, 0x13]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&load, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after(&before, 3);
    expected.mxcsr = u64::from(value);
    expected.fpcr = Fixture::mxcsr_fpcr(before.fpcr, expected.mxcsr);
    assert_eq!(actual, expected);

    for bit in [6, 16, 31] {
        let value = before.mxcsr as u32 | (1 << bit);
        fixture.write_bytes(SLOT as usize, &value.to_le_bytes());
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&load, &mut actual) else {
            panic!("reserved MXCSR bit {bit} did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code()),
            (libc::SIGSEGV, libc::SI_KERNEL)
        );
        let mut expected = before.clone();
        expected.exit = ExitKind::X64GeneralProtection.encode(3);
        assert_eq!(actual, expected);
    }

    for code in [store, load] {
        let mut actual = before.clone();
        actual.gpr[3] = CAPACITY as u64 - 2;
        let fault_before = actual.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("out-of-window MXCSR access did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(actual, fault_before);
    }
}

#[test]
fn legacy_environment_roundtrip_preserves_all_fields_and_reserved_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    let before = input(&fixture);
    let expected = expected_environment(&before);
    fixture.write_bytes(SLOT as usize, &[0xcc; 28]);
    let store = fixture.code(PC, &[0xd9, 0x33]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&store, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, after(&before, 2));
    assert_eq!(
        &fixture.bytes()[SLOT as usize..SLOT as usize + 28],
        &expected
    );

    let load = fixture.code(PC, &[0xd9, 0x23]);
    let mut initial = fixture.state(PC, STACK);
    initial.gpr[3] = SLOT;
    let mut actual = initial.clone();
    assert_eq!(
        fixture.execute(&load, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after(&initial, 2);
    expected.x87_status = before.x87_status;
    expected.x87_selectors = before.x87_selectors;
    expected.x87_ip = u64::from(before.x87_ip as u32);
    expected.x87_dp = u64::from(before.x87_dp as u32);
    assert_eq!(actual, expected);
}

#[test]
fn finit_and_wait_have_distinct_state_effects_and_faults_preserve_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let before = input(&fixture);
    let init = fixture.code(PC, &[0xdb, 0xe3]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&init, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after(&before, 2);
    expected.x87_status = 0x037f | (0xffff_u64 << 32);
    expected.x87_selectors = 0;
    expected.x87_ip = 0;
    expected.x87_dp = 0;
    assert_eq!(actual, expected);

    for bytes in [&[0xd9, 0xd0][..], &[0x9b][..]] {
        let code = fixture.code(PC, bytes);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, after(&before, bytes.len()));
    }

    for bytes in [&[0xd9, 0x33][..], &[0xd9, 0x23][..]] {
        let code = fixture.code(PC, bytes);
        let mut actual = before.clone();
        actual.gpr[3] = CAPACITY as u64 - 2;
        let fault_before = actual.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("out-of-window FP environment access did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(actual, fault_before);
    }
}
