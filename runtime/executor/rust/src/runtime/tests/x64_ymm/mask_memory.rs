//! AVX 掩码读写的故障抑制、别名与逐 lane 提交。
use super::*;

#[derive(Clone, Copy)]
struct Form {
    load: u8,
    store: u8,
    bytes: usize,
    narrow: u8,
    wide: u8,
}

const FORMS: [Form; 4] = [
    Form {
        load: 0x2c,
        store: 0x2e,
        bytes: 4,
        narrow: 0x71,
        wide: 0x75,
    },
    Form {
        load: 0x2d,
        store: 0x2f,
        bytes: 8,
        narrow: 0x71,
        wide: 0x75,
    },
    Form {
        load: 0x8c,
        store: 0x8e,
        bytes: 4,
        narrow: 0x71,
        wide: 0x75,
    },
    Form {
        load: 0x8c,
        store: 0x8e,
        bytes: 8,
        narrow: 0xf1,
        wide: 0xf5,
    },
];

fn data() -> [u8; 32] {
    core::array::from_fn(|index| (index as u8).wrapping_add(0x30))
}

fn mask() -> [u8; 32] {
    let mut mask = [0; 32];
    for lane in 0..8 {
        if lane % 2 == 0 {
            mask[lane * 4 + 3] = 0x80;
        }
    }
    for lane in 0..4 {
        if lane % 2 == 0 {
            mask[lane * 8 + 7] |= 0x80;
        }
    }
    mask
}

fn selected(input: [u8; 16], mask: [u8; 16], bytes: usize, load: bool) -> [u8; 16] {
    core::array::from_fn(|index| {
        let lane = index / bytes;
        let active = mask[lane * bytes + bytes - 1] & 0x80 != 0;
        if active == load { input[index] } else { 0 }
    })
}

fn before(fixture: &Fixture) -> Frame {
    let data = data();
    let mask = mask();
    let mut before = state(fixture);
    before.gpr[3] = 0x2000;
    before.q[1].copy_from_slice(&mask[..16]);
    before.q[17].copy_from_slice(&mask[16..]);
    before.q[3].copy_from_slice(&data[..16]);
    before.q[19].copy_from_slice(&data[16..]);
    before
}

fn expected_load(before: &Frame, form: Form, wide: bool) -> Frame {
    let mut expected = finish(before, 5);
    let data = data();
    let mask = mask();
    expected.q[2] = selected(
        data[..16].try_into().unwrap(),
        mask[..16].try_into().unwrap(),
        form.bytes,
        true,
    );
    expected.q[18] = if wide {
        selected(
            data[16..].try_into().unwrap(),
            mask[16..].try_into().unwrap(),
            form.bytes,
            true,
        )
    } else {
        [0; 16]
    };
    expected
}

fn expected_store(form: Form, wide: bool) -> [u8; 32] {
    let data = data();
    let mask = mask();
    let mut result = [0xa5; 32];
    let bytes = if wide { 32 } else { 16 };
    for lane in 0..bytes / form.bytes {
        if mask[lane * form.bytes + form.bytes - 1] & 0x80 != 0 {
            result[lane * form.bytes..(lane + 1) * form.bytes]
                .copy_from_slice(&data[lane * form.bytes..(lane + 1) * form.bytes]);
        }
    }
    result
}

fn encoding(form: Form, load: bool, wide: bool, modrm: u8) -> Vec<u8> {
    vec![
        0xc4,
        0xe2,
        if wide { form.wide } else { form.narrow },
        if load { form.load } else { form.store },
        modrm,
    ]
}

fn execute_mask(fixture: &mut Fixture, before: &Frame, bytes: &[u8], expected: &Frame) {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        &actual,
        expected,
        "bytes={bytes:02x?} differences={}",
        super::packed_convert::differences(&actual, expected)
    );
}

#[test]
fn masked_loads_and_stores_select_only_active_elements() {
    for form in FORMS {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(0x2000, &data());
        let before = before(&fixture);
        for wide in [false, true] {
            let expected = expected_load(&before, form, wide);
            let bytes = encoding(form, true, wide, 0x13);
            fixture.write_bytes(0x2000, &data());
            execute_mask(&mut fixture, &before, &bytes, &expected);

            let bytes = encoding(form, false, wide, 0x1b);
            fixture.write_bytes(0x2000, &[0xa5; 32]);
            let expected = finish(&before, 5);
            execute_mask(&mut fixture, &before, &bytes, &expected);
            assert_eq!(
                &fixture.bytes()[0x2000..0x2020],
                &expected_store(form, wide)
            );
        }
    }
}

#[test]
fn masked_load_destination_can_alias_the_mask() {
    let form = FORMS[0];
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &data());
    let before = before(&fixture);
    for wide in [false, true] {
        let mut expected = finish(&before, 5);
        expected.q[1] = expected_load(&before, form, wide).q[2];
        expected.q[17] = expected_load(&before, form, wide).q[18];
        execute_mask(
            &mut fixture,
            &before,
            &encoding(form, true, wide, 0x0b),
            &expected,
        );
    }
}

#[test]
fn masked_off_elements_do_not_generate_addresses_or_access_memory() {
    for form in FORMS {
        for wide in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let mut before = state(&fixture);
            before.gpr[3] = CAPACITY as u64;
            before.q[1] = [0; 16];
            before.q[17] = [0; 16];
            let mut expected = finish(&before, 5);
            expected.q[2] = [0; 16];
            expected.q[18] = [0; 16];
            execute_mask(
                &mut fixture,
                &before,
                &encoding(form, true, wide, 0x13),
                &expected,
            );
            execute_mask(
                &mut fixture,
                &before,
                &encoding(form, false, wide, 0x1b),
                &finish(&before, 5),
            );

            before.gpr[3] = CAPACITY as u64 - form.bytes as u64;
            before.q[1][form.bytes - 1] = 0x80;
            let last = &data()[32 - form.bytes..];
            fixture.write_bytes(CAPACITY - form.bytes, last);
            let mut expected = finish(&before, 5);
            expected.q[2] = [0; 16];
            expected.q[2][..form.bytes].copy_from_slice(last);
            expected.q[18] = [0; 16];
            execute_mask(
                &mut fixture,
                &before,
                &encoding(form, true, wide, 0x13),
                &expected,
            );

            fixture.write_bytes(CAPACITY - 32, &[0xa5; 32]);
            let bytes = encoding(form, false, wide, 0x1b);
            let expected = finish(&before, 5);
            execute_mask(&mut fixture, &before, &bytes, &expected);
            let mut memory = [0xa5; 32];
            memory[32 - form.bytes..].copy_from_slice(&before.q[3][..form.bytes]);
            assert_eq!(&fixture.bytes()[CAPACITY - 32..], &memory);
        }
    }
}

fn every_masked_load_brk(fixture: &mut Fixture, bytes: &[u8], before: &Frame, expected: &Frame) {
    let artifact = Fixture::artifact(PC, bytes, target());
    fixture.every_word_matches_boundary(
        &artifact,
        BoundaryOptions::exact("masked-load")
            .verify_completion()
            .capture_trapped(),
        |fixture| {
            fixture.write_bytes(0x2000, &data());
            BoundarySnapshot::registers(before.clone(), expected.clone())
        },
    );
}

#[test]
fn every_masked_load_brk_recovers_original_or_complete_state() {
    for form in FORMS {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(0x2000, &data());
        let before = before(&fixture);
        for wide in [false, true] {
            let bytes = encoding(form, true, wide, 0x13);
            let expected = expected_load(&before, form, wide);
            every_masked_load_brk(&mut fixture, &bytes, &before, &expected);
        }
    }
}

fn every_masked_store_brk(
    fixture: &mut Fixture,
    form: Form,
    wide: bool,
    before: &Frame,
    expected: &Frame,
) {
    let bytes = encoding(form, false, wide, 0x1b);
    let artifact = Fixture::artifact(PC, &bytes, target());
    let final_memory = expected_store(form, wide);
    let total_bytes = if wide { 32 } else { 16 };
    let mask = mask();
    let data = data();
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("masked-store").capture_trapped(),
        |fixture| {
            fixture.write_bytes(0x2000, &[0xa5; 32]);
            (before.clone(), ())
        },
        |fixture, offset, actual, ()| {
            if actual == *expected {
                assert_eq!(&fixture.bytes()[0x2000..0x2020], &final_memory);
            } else {
                assert_eq!(
                    &actual, before,
                    "offset={offset} actual_q2={:02x?} before_q2={:02x?} actual_q18={:02x?} before_q18={:02x?}",
                    actual.q[2], before.q[2], actual.q[18], before.q[18]
                );
                let memory = &fixture.bytes()[0x2000..0x2020];
                let valid = (0..=total_bytes / form.bytes).any(|committed| {
                    let mut stage = [0xa5; 32];
                    for lane in 0..committed {
                        if mask[lane * form.bytes + form.bytes - 1] & 0x80 != 0 {
                            stage[lane * form.bytes..(lane + 1) * form.bytes].copy_from_slice(
                                &data[lane * form.bytes..(lane + 1) * form.bytes],
                            );
                        }
                    }
                    memory == stage
                });
                assert!(
                    valid,
                    "unexpected masked store stage at {offset}: {memory:02x?}"
                );
            }
        },
        |fixture, offset, actual, ()| {
            assert_eq!(&actual, expected, "offset={offset}");
            assert_eq!(&fixture.bytes()[0x2000..0x2020], &final_memory);
        },
    );
}

#[test]
fn every_masked_store_brk_preserves_only_committed_lanes() {
    for form in FORMS {
        let mut fixture = Fixture::new(CAPACITY);
        let before = before(&fixture);
        for wide in [false, true] {
            let expected = finish(&before, 5);
            every_masked_store_brk(&mut fixture, form, wide, &before, &expected);
        }
    }
}

#[test]
fn maskmovdqu_and_vmaskmovdqu_store_selected_bytes_suppress_faults_and_preserve_upper_ymm() {
    let payload: [u8; 16] = core::array::from_fn(|i| 0x10 + i as u8);
    let mask_bytes: [u8; 16] = [
        0x80, 0x7f, 0xff, 0x00, 0x81, 0x01, 0x00, 0xfe, 0x7e, 0x80, 0x00, 0x90, 0x10, 0x20, 0x80,
        0x7f,
    ];
    let mut expected_mem = [0xa5u8; 16];
    for i in 0..16 {
        if mask_bytes[i] & 0x80 != 0 {
            expected_mem[i] = payload[i];
        }
    }

    for bytes in [
        &[0x66u8, 0x0f, 0xf7, 0xc1][..],
        &[0xc5, 0xf9, 0xf7, 0xc1][..],
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(0x2000, &[0xa5; 16]);
        let mut before = state(&fixture);
        before.gpr[7] = 0x2000;
        before.q[0] = payload;
        before.q[1] = mask_bytes;
        before.q[16] = [0xdd; 16];
        before.q[17] = [0xee; 16];
        let expected = finish(&before, bytes.len());
        execute_mask(&mut fixture, &before, bytes, &expected);
        assert_eq!(&fixture.bytes()[0x2000..0x2010], &expected_mem);

        // 末页边界故障抑制：仅字节 0、2 置 MSB=1，字节 3..16 越过映射末页但 MSB=0 不得触发 SIGSEGV。
        fixture.write_bytes(CAPACITY - 3, &[0xa5; 3]);
        let mut boundary = before.clone();
        boundary.gpr[7] = (CAPACITY - 3) as u64;
        boundary.q[1] = [
            0x80, 0x7f, 0xff, 0x7f, 0x00, 0x01, 0x7f, 0x00, 0x00, 0x7f, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x7f,
        ];
        execute_mask(
            &mut fixture,
            &boundary,
            bytes,
            &finish(&boundary, bytes.len()),
        );
        assert_eq!(
            &fixture.bytes()[CAPACITY - 3..CAPACITY],
            &[payload[0], 0xa5, payload[2]]
        );
    }

    // 0x67 32 位 EDI 截断 + FS 段覆盖（67 64 c5 f9 f7 c1）。
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2100, &[0xa5; 16]);
    let mut before = state(&fixture);
    before.gpr[7] = 0xdead_beef_0000_2000;
    before.tls[2] = 0x100;
    before.q[0] = payload;
    before.q[1] = mask_bytes;
    let bytes = [0x67, 0x64, 0xc5, 0xf9, 0xf7, 0xc1];
    execute_mask(&mut fixture, &before, &bytes, &finish(&before, 6));
    assert_eq!(&fixture.bytes()[0x2100..0x2110], &expected_mem);
}
