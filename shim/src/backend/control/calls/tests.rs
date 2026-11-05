use crate::{
    backend::{Artifact, Compiler},
    frontend::{Block, Scan},
    recovery::{Location, Pc},
    source::{Isa, Source},
    target::{A64Features, Target},
};
mod walk;

fn compile(pc: u64, words: &[u32], scan: bool) -> Artifact {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let source = Source::new(Isa::A64, pc, bytes).unwrap();
    let features = A64Features::new(false, false);
    let block = if scan {
        let Scan::Complete(block) = Block::scan(pc, source, features).unwrap() else {
            panic!("supplied source");
        };
        block
    } else {
        Block::linear(source, features).unwrap()
    };
    Compiler::compile_block(block, Target::new(features, features).unwrap()).unwrap()
}

#[test]
fn linear_calls_keep_the_existing_cold_capture() {
    let code = compile(0x1000, &[0x9400_0000, 0xd65f_03c0], false);
    assert!(
        code.state_points()
            .iter()
            .any(|point| point.pc == Pc::TargetConstant(0x1000))
    );
    let words: Vec<_> = code
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    assert!(!words.contains(&0xca11_03d1)); // no RET LR equality guard.
}

#[test]
fn large_call_lr_is_complete_at_every_constant_and_branch_word() {
    let pc = 0x1234_5678_9abc_0000;
    let code = compile(pc, &[0x9400_0000, 0xd65f_03c0], true);
    let words: Vec<_> = code.code()[..16]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    let mut lr = 0;
    for (index, word) in words.into_iter().enumerate() {
        assert_eq!(word & 31, 30);
        assert_eq!((word >> 21) & 3, index as u32);
        let part = u64::from((word >> 5) & 0xffff);
        lr |= part << (index * 16);
        let point = code
            .state_points()
            .iter()
            .find(|point| point.start <= index as u32 * 4 && index as u32 * 4 < point.end)
            .unwrap();
        assert_eq!(point.pc, Pc::Guest(pc));
        assert!(
            code.layouts()[point.layout as usize]
                .bindings
                .iter()
                .any(|binding| {
                    binding.register == crate::ir::Register::Gpr(30)
                        && binding.location == Location::GuestPc(pc + 4)
                })
        );
    }
    assert_eq!(lr, pc + 4);
    assert_eq!(
        u32::from_le_bytes(code.code()[16..20].try_into().unwrap()) & 0xfc00_0000,
        0x1400_0000
    );
}

fn choices(count: usize) -> Vec<u32> {
    let mut words = Vec::new();
    for index in 0..count {
        // Both arms are genuine CFG edges, not metadata-only return choices.
        words.push(if index + 1 == count {
            0xd503_201f
        } else {
            0x3400_0060
        });
        let call = words.len() as i64;
        words.push(0x9400_0000 | ((-call as u32) & 0x03ff_ffff));
        words.push(0xd65f_0260); // RET X19.
    }
    words
}

#[test]
fn many_returns_share_one_linear_sized_dispatch_and_use_target_recovery() {
    let mut previous = 0;
    for count in [256, 1024] {
        let words = choices(count);
        let code = compile(0x1000, &words, true);
        let guards = code
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|word| u32::from_le_bytes(**word) == 0xca11_0211)
            .count();
        assert_eq!(
            guards, count,
            "one full equality guard per leaf, not per RET"
        );
        assert!(code.code().len() < count * 96 + 1024);
        if previous != 0 {
            assert!(code.code().len() < previous * 5);
        }
        previous = code.code().len();
        let first_shared = code
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|word| u32::from_le_bytes(*word) == 0xca11_0211)
            .unwrap()
            * 4;
        let point = code
            .state_points()
            .iter()
            .find(|point| point.start as usize <= first_shared && first_shared < point.end as usize)
            .unwrap();
        assert_eq!(point.pc, Pc::Target);
        let depths: Vec<_> = (0..count)
            .map(|index| walk::path(&code, 0x1008 + index as u64 * 12))
            .collect();
        let depth = depths.iter().map(|path| path.0).max().unwrap();
        let steps = depths.iter().map(|path| path.1).max().unwrap();
        assert!(
            depth <= 12,
            "actual word paths must remain bounded by the varying source PC bits"
        );
        eprintln!(
            "call-region candidates={count} source={} native={} max_partition_tests={depth} max_native_guard_words={steps}",
            code.source().byte_len(),
            code.code().len()
        );
    }
}
