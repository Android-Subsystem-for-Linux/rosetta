//! 区域内真实 BL/LR/RET；经原 ExecutionThread 执行，不直接调用 native thunk。
mod recovery;
mod values;

use super::*;
use crate::frontend::{Block, Scan};

fn region(pc: u64, words: &[u32]) -> Artifact {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let Scan::Complete(block) = Block::scan(
        pc,
        Source::new(Isa::A64, pc, bytes).unwrap(),
        target().guest_a64(),
    )
    .unwrap() else {
        panic!("supplied region")
    };
    assert!(!block.continuations().is_empty());
    let code = Compiler::compile_block(block, target()).unwrap();
    capture(&code);
    code
}

fn program(multiple: bool, register: u8, stack_return: bool) -> Vec<u32> {
    let ret = 0xd65f_0000 | (u32::from(register) << 5);
    if multiple {
        vec![
            0x3400_0100, // CBZ W0,RET at +32.
            0x5100_0400, // SUB W0,W0,#1.
            0x3500_0061, // CBNZ W1,second BL at +20.
            0x97ff_fffd, // BL entry; continuation +16.
            0x1400_0005, // B SVC at +36.
            0x97ff_fffb, // BL entry; continuation +24.
            0x9100_1c42, // ADD X2,X2,#7.
            0x1400_0002, // B SVC.
            ret,
            0xd400_0001,
        ]
    } else {
        let mut words = vec![
            0x3400_0080, // CBZ W0,base case at +16.
            0x5100_0400, // SUB W0,W0,#1.
            0x97ff_fffe, // BL entry; continuation +12.
            0xd400_0001,
        ];
        if stack_return {
            words.push(0xf940_03fe); // LDR X30,[SP]: real mutable return address.
        }
        words.push(ret);
        words
    }
}

fn publish(arena: &mut Arena, artifact: Artifact) -> Arc<Executable> {
    arena.publish(Arc::new(artifact)).unwrap()
}

fn initial(pc: u64, flags: u64) -> Frame {
    let mut state = frame(Isa::A64);
    state.pc = pc;
    state.flags = flags;
    state.fpcr = 0x0040_0000;
    state.fpsr = 0x0800_0001;
    state.gpr[0] = 1;
    state.gpr[1] = 0;
    state
}
