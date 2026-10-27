use shim::{
    backend::Compiler,
    frontend::{self, Block, DecodeError, MAX_SOURCE_BYTES, Scan},
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

const PC: u64 = 0x1000;

fn features() -> A64Features {
    A64Features::new(false, false)
}

fn block(entry: u64, bytes: &[u8]) -> Block {
    let Scan::Complete(block) =
        Block::scan(entry, Source::new(Isa::X64, PC, bytes).unwrap(), features()).unwrap()
    else {
        panic!("complete input");
    };
    block
}

#[test]
fn each_byte_can_be_an_entry_and_unreachable_bytes_are_not_decoded() {
    for offset in 0..15 {
        let mut bytes = vec![0x06; offset]; // invalid in long mode
        bytes.extend([0xb8, 42, 0, 0, 0, 0xeb, 0x40]);
        bytes.extend([0x06; 16]);
        let region = block(PC + offset as u64, &bytes);
        assert_eq!(region.entry(), PC + offset as u64);
        assert_eq!(region.source().start(), region.entry());
        assert_eq!(region.source().byte_len(), 7);
        assert_eq!(region.instructions().len(), 2);
        let target = Target::new(features(), features())
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48);
        assert_eq!(
            Compiler::compile_block(region, target).unwrap().entry(),
            PC + offset as u64
        );
    }
}

#[test]
fn overlapping_streams_share_bytes_but_keep_distinct_instruction_entries() {
    // JZ +4; MOV EAX,0x90c0ff01 overlaps INC EAX; NOP; MOV ECX,7; JMP outside.
    let bytes = [
        0x74, 2, 0xb8, 1, 0xff, 0xc0, 0x90, 0xb9, 7, 0, 0, 0, 0xeb, 0x40,
    ];
    let region = block(PC, &bytes);
    assert_eq!(region.source().segments().len(), 1);
    assert_eq!(region.source().segments()[0].bytes(), bytes);
    assert_eq!(
        region
            .instructions()
            .iter()
            .map(|i| i.pc - PC)
            .collect::<Vec<_>>(),
        [0, 2, 4, 6, 7, 12]
    );
    // The shorter last stream ends before the earlier MOV's immediate ends.
    let bytes = [0x74, 2, 0x48, 0xb8, 0x90, 0x06, 0, 0, 0, 0, 0, 0];
    let region = block(PC, &bytes);
    assert_eq!(region.source().segments()[0].bytes(), bytes);
    assert_eq!(region.instructions().last().unwrap().next_pc(), PC + 5);
    assert_eq!(region.source().end(), PC + 12);
}

#[test]
fn backward_branches_keep_the_real_entry_and_calls_stay_cold() {
    let bytes = [0x83, 0xc0, 1, 0x83, 0xe9, 1, 0x75, 0xf8];
    let region = block(PC + 3, &bytes);
    assert_eq!(region.entry(), PC + 3);
    assert_eq!(region.source().start(), PC);
    assert_eq!(region.instructions().len(), 3);
    for bytes in [
        &[0xe8, 0, 0, 0, 0][..],
        &[0xff, 0xd0],
        &[0xc3],
        &[0xff, 0xe0],
    ] {
        let mut source = bytes.to_vec();
        source.extend([0x90; 16]);
        let region = block(PC, &source);
        assert_eq!(region.instructions().len(), 1);
        assert_eq!(region.source().byte_len(), bytes.len());
        assert!(region.continuations().is_empty());
    }
}

#[test]
fn entry_requests_only_the_first_missing_byte_and_page_tail_nop_needs_no_more() {
    let bytes = [0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8];
    for prefix in 1..bytes.len() {
        let entry = 0x2000 - prefix as u64;
        let input = Source::new(Isa::X64, entry, &bytes[..prefix]).unwrap();
        assert!(matches!(
            Block::scan(entry, input.clone(), features()).unwrap(),
            Scan::More { pc: 0x2000 }
        ));
        assert!(
            matches!(Block::partial(entry, input, features()), Err(DecodeError::Truncated { pc, .. }) if pc == entry)
        );
        let input = Source::from_segments(
            Isa::X64,
            vec![
                (entry, bytes[..prefix].into()),
                (0x2000, bytes[prefix..].into()),
            ],
        )
        .unwrap();
        let Scan::Complete(region) = Block::scan(entry, input, features()).unwrap() else {
            panic!("both real pages supplied");
        };
        assert_eq!(region.source().byte_len(), bytes.len());
    }
    let input = Source::new(Isa::X64, 0x1fff, [0x90]).unwrap();
    let Scan::Complete(region) = Block::scan(0x1fff, input, features()).unwrap() else {
        panic!("one byte NOP is complete");
    };
    assert_eq!(region.source().byte_len(), 1);
}

#[test]
fn future_bad_or_partial_instructions_are_cold_cuts_but_entry_errors_are_real() {
    for tail in [&[0x06][..], &[0x0f, 0xae, 0x10], &[0x48, 0xb8, 1]] {
        let mut bytes = vec![0x90];
        bytes.extend(tail);
        let region = block(PC, &bytes);
        assert_eq!(region.instructions().len(), 1);
        assert_eq!(region.source().byte_len(), 1);
        assert!(region.deferred().is_empty());
    }
    for bytes in [&[0x06][..], &[0x0f, 0xae, 0x10]] {
        assert!(Block::scan(PC, Source::new(Isa::X64, PC, bytes).unwrap(), features()).is_err());
    }
}

#[test]
fn byte_budget_uses_real_instruction_ends_and_length_limit_is_fifteen() {
    let mut long = vec![0x66; 14];
    long.push(0x90);
    assert_eq!(frontend::x64::decode(&long, PC).unwrap().length, 15);
    for extra in [0, 1] {
        let mut bytes = vec![0x90; MAX_SOURCE_BYTES - 15 + extra];
        bytes.extend(&long);
        let region = block(PC, &bytes);
        assert_eq!(
            region.source().byte_len(),
            if extra == 0 {
                MAX_SOURCE_BYTES
            } else {
                MAX_SOURCE_BYTES - 14
            }
        );
    }
    let mut overlong = vec![0x66; 14];
    overlong.extend([0x0f, 0x1f, 0]);
    for length in [15, 16, 17] {
        assert!(matches!(
            frontend::x64::decode(&overlong[..length], PC),
            Err(DecodeError::Invalid { .. })
        ));
    }
}
