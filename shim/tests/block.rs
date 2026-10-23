use shim::{
    frontend::{Block, DecodeError, MAX_SOURCE_BYTES, Scan},
    ir::{ExitKind, Operation},
    source::{Isa, Source},
    target::A64Features,
};

mod block {
    mod boundaries;
    mod exclusive;
    mod partial;
    mod segments;
}

const LOAD: u32 = 0x885f_fc03; // LDAXR W3,[X0]
const STORE: u32 = 0x8804_fc02; // STLXR W4,W2,[X0]
const CLEAR: u32 = 0xd503_3f5f;
const RET: u32 = 0xd65f_03c0;
const NOP: u32 = 0xd503_201f;

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn source(pc: u64, words: &[u32]) -> Source {
    Source::new(Isa::A64, pc, bytes(words)).unwrap()
}

fn complete(pc: u64, words: &[u32]) -> Block {
    match Block::scan(pc, source(pc, words), A64Features::new(false)).unwrap() {
        Scan::Complete(block) => block,
        Scan::More { pc } => panic!("unexpected missing source: {pc:#x}"),
    }
}

#[test]
fn ordinary_prefix_preserves_first_error_and_stops_before_future_error() {
    let block = complete(0x1000, &[NOP, 0xffff_ffff]);
    assert_eq!(block.source().segments()[0].bytes(), NOP.to_le_bytes());
    assert_eq!(block.instructions().len(), 1);
    assert!(
        Block::scan(
            0x1000,
            source(0x1000, &[0xffff_ffff]),
            A64Features::new(false)
        )
        .is_err()
    );
    assert!(matches!(
        Block::scan(0x1000, source(0x1004, &[NOP]), A64Features::new(false)),
        Err(DecodeError::Truncated { pc: 0x1000, .. })
    ));
}

#[test]
fn hosted_budget_does_not_limit_general_linear_compilation() {
    let words = vec![NOP; MAX_SOURCE_BYTES / 4 + 1];
    let source = Source::new(Isa::A64, 0x1000, bytes(&words)).unwrap();
    let linear = Block::linear(source, A64Features::new(false)).unwrap();
    assert_eq!(linear.instructions().len(), words.len());
    let hosted = complete(0x1000, &words);
    assert_eq!(hosted.source().byte_len(), MAX_SOURCE_BYTES);
    let x64 = Source::new(Isa::X64, 0x1000, vec![0x90; MAX_SOURCE_BYTES + 1]).unwrap();
    let x64 = Block::linear(x64, A64Features::new(false)).unwrap();
    assert_eq!(x64.instructions().len(), MAX_SOURCE_BYTES + 1);
}

#[test]
fn unconditional_ordinary_exit_does_not_decode_unreachable_data() {
    let block = complete(0x1000, &[RET, 0xffff_ffff]);
    assert_eq!(block.source().byte_len(), 4);
    assert_eq!(block.instructions().len(), 1);
}
