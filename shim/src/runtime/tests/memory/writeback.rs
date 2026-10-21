//! 连续访存与分支合流后的 SP 写回和对齐证明。

use super::*;
use crate::runtime::tests::target;

#[test]
fn indexed_sp_writeback_is_visible_before_a_later_alignment_fault() {
    for store in [false, true] {
        for mode in [1, 3] {
            for offset in [-16i16, -1, 1, 16] {
                let first = (if store { 0xf800_03e0 } else { 0xf840_03e0 })
                    | (((offset as u32) & 511) << 12)
                    | (mode << 10);
                let bytes: Vec<_> = [first, 0xf940_03e1u32]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect();
                let artifact =
                    Compiler::compile(Source::new(Isa::A64, PC, bytes).unwrap(), target()).unwrap();
                let mut arena = Arena::new(65536).unwrap();
                let code = arena.publish(Arc::new(artifact)).unwrap();
                let mut thread = ExecutionThread::new().unwrap();
                let mut data = memory::<2048>();
                let mut expected_memory = data;
                let mut state = initial();
                let mut expected = state.clone();
                let address = if mode == 3 { 512i16 + offset } else { 512 } as usize;
                expected.sp = (512i16 + offset) as u64;
                expected.pc = PC + 4;
                if store {
                    expected_memory[address..address + 8]
                        .copy_from_slice(&state.gpr[0].to_le_bytes());
                } else {
                    expected.gpr[0] = loaded(&data[address..], 3, 1);
                }
                let stop =
                    unsafe { thread.run(&code, &mut state, data.as_mut_ptr() as u64) }.unwrap();
                if offset % 16 == 0 {
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    expected.pc = PC + 8;
                    expected.gpr[1] = loaded(&expected_memory[expected.sp as usize..], 3, 1);
                } else {
                    let Stop::Fault(fault) = stop else {
                        panic!("unaligned written SP must fault")
                    };
                    assert_eq!(
                        (fault.signal(), fault.address()),
                        (libc::SIGBUS, expected.sp)
                    );
                }
                architectural_eq(&state, &expected);
                assert_eq!(data, expected_memory);
            }
        }
    }
}

#[test]
fn branch_into_a_block_cannot_reuse_skipped_writeback_alignment_proof() {
    let bytes: Vec<_> = [0xb500_0042u32, 0xf841_07e0, 0xf900_03e1]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let artifact = Compiler::compile(Source::new(Isa::A64, PC, bytes).unwrap(), target()).unwrap();
    let mut arena = Arena::new(65536).unwrap();
    let code = arena.publish(Arc::new(artifact)).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut data = memory::<2048>();
    let before_memory = data;
    let mut state = initial();
    state.sp = 513;
    state.gpr[2] = 1;
    let mut expected = state.clone();
    expected.pc = PC + 8;
    let Stop::Fault(fault) =
        unsafe { thread.run(&code, &mut state, data.as_mut_ptr() as u64) }.unwrap()
    else {
        panic!("branch target must check its own incoming SP")
    };
    assert_eq!((fault.signal(), fault.address()), (libc::SIGBUS, 513));
    architectural_eq(&state, &expected);
    assert_eq!(data, before_memory);
}
