//! 普通可达区域在一次真实入场中完成；数据空洞不参与译码或恢复。
use super::*;
use crate::frontend::{Block, Scan};

mod range;
mod state;

fn region(entry: u64, words: &[u32]) -> Arc<Executable> {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let Scan::Complete(block) = Block::scan(entry, source, target().guest_a64()).unwrap() else {
        panic!("ordinary regions do not request more source");
    };
    assert!(block.deferred().is_empty());
    let artifact = Compiler::compile_block(block, target()).unwrap();
    capture(&artifact);
    Arena::new(4 * 1024 * 1024)
        .unwrap()
        .publish(Arc::new(artifact))
        .unwrap()
}
