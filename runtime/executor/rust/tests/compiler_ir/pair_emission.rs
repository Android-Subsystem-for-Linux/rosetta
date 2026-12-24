use shim::target::{A64Features, Target};
use shim::{
    backend::Compiler,
    recovery::Pc,
    source::{Isa, Source},
};

#[test]
fn ordinary_pairs_keep_one_native_access_and_direct_writeback() {
    // NDK assembler: ldp x0,x1,[x2,#16]; stp w0,w1,[x2],#8;
    // ldpsw x0,x1,[x2,#-8]!; ldp q30,q31,[x2,#32]. Indexed forms advance x2
    // first (add/sub x2,x2,#8), then access the original mapping in x16.
    for (source, expected) in [
        (0xa941_0440u32, vec![0x8b02_0370, 0xa941_0600]),
        (0x2881_0440, vec![0x8b02_0370, 0x9100_2042, 0x2900_0600]),
        (0x69ff_0440, vec![0x8b02_0370, 0xd100_2042, 0x697f_0600]),
        (0xad41_7c5e, vec![0x8b02_0370, 0xad41_7e1e]),
    ] {
        let access = (expected.len() as u32 - 1) * 4;
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0, source.to_le_bytes().as_slice()).unwrap(),
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        let words: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .take(expected.len())
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(words, expected, "{source:08x}");
        let memory: Vec<_> = artifact
            .state_points()
            .iter()
            .filter(|point| point.memory)
            .collect();
        assert_eq!(memory.len(), 1);
        assert_eq!(
            (memory[0].start, memory[0].end, memory[0].pc),
            (access, access + 4, Pc::Guest(0))
        );
        assert!(
            artifact
                .state_points()
                .iter()
                .any(|point| point.start == access + 4
                    && point.pc == Pc::TargetConstant(4)
                    && !point.memory)
        );
    }
}

#[test]
fn duplicate_protected_store_source_does_not_borrow_an_unrelated_register() {
    // stp x16,x16,[x2]：两个项共享同一个架构输入。
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0, &0xa900_4050u32.to_le_bytes()[..]).unwrap(),
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap(),
    )
    .unwrap();
    let memory = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    assert_eq!(memory.start, 8); // ADD + 一次 Frame 源装入。
    assert_eq!(memory.end, 12);
    assert_eq!(artifact.layouts().len(), 1); // 没有借用普通 GPR 的恢复记录。
    let word = u32::from_le_bytes(artifact.code()[8..12].try_into().unwrap());
    assert_eq!(word, 0xa900_4611); // stp x17,x17,[x16]
}

#[test]
fn sp_writeback_pairs_and_simd_stay_single_native_instructions() {
    // LDP W0,W1,[SP],#4; LDP X0,X1,[SP],#16; LDP D0,D1,[SP],#8;
    // LDP Q0,Q1,[SP],#16; LDR B0,[SP],#1; LDR Q0,[SP],#16. The hardware SP
    // writeback is the commit and the hardware checks the original SP.
    for first in [
        0x28c0_87e0u32,
        0xa8c1_07e0,
        0x6cc0_87e0,
        0xacc0_87e0,
        0x3c40_17e0,
        0x3cc1_07e0,
    ] {
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0, first.to_le_bytes().as_slice()).unwrap(),
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            u32::from_le_bytes(artifact.code()[..4].try_into().unwrap()),
            first,
            "{first:08x}"
        );
        let memory: Vec<_> = artifact
            .state_points()
            .iter()
            .filter(|point| point.memory)
            .collect();
        assert_eq!((memory.len(), memory[0].start, memory[0].end), (1, 0, 4));
    }
}
