//! 用实际 native 展开量验证边界；输入字编码和分支目标计算独立于后端实现。
use shim::{
    backend::{Artifact, Compiler},
    recovery::NativeState,
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

#[path = "support/registers.rs"]
mod registers;

const FILL: u32 = 0x8b01_0000; // add x0,x0,x1：一条 native 指令。
const LOAD: u32 = 0xf940_0420; // ldr x0,[x1,#8]：地址平移后两条 native 指令。

fn compile(isa: Isa, bytes: Vec<u8>) -> Artifact {
    let features = A64Features::new(false, false);
    Compiler::compile(
        Source::new(isa, 0, bytes).unwrap(),
        Target::new(features, features)
            .unwrap()
            .with_x64_address_width(shim::target::X64AddressWidth::Bits48),
    )
    .unwrap()
}

fn a64(words: &[u32]) -> Artifact {
    compile(
        Isa::A64,
        words.iter().flat_map(|word| word.to_le_bytes()).collect(),
    )
}

fn word(code: &Artifact, offset: usize) -> u32 {
    u32::from_le_bytes(code.code()[offset..offset + 4].try_into().unwrap())
}

fn bit(register: u32, bit: u32, nonzero: bool, delta: i32) -> u32 {
    0x3600_0000
        | ((bit & 32) << 26)
        | ((bit & 31) << 19)
        | (u32::from(nonzero) << 24)
        | (((delta >> 2) as u32 & 0x3fff) << 5)
        | register
}

fn target(code: &Artifact, offset: usize) -> usize {
    let instruction = word(code, offset);
    assert_eq!(instruction & 0xfc00_0000, 0x1400_0000);
    let delta = ((instruction << 6) as i32 >> 6) as i64 * 4;
    usize::try_from(offset as i64 + delta).unwrap()
}

fn recovery(code: &Artifact, offset: usize, pc: u64) {
    let mut saved = Frame::new(Isa::A64);
    saved.gpr = core::array::from_fn(|index| 0x1020_3040_5060_0000 | index as u64);
    saved.flags = 0x8000_0000_0000_0201;
    saved.q = core::array::from_fn(|i| [i as u8; 16]);
    for nzcv in 0..16 {
        let native = NativeState {
            gpr: saved.gpr,
            sp: saved.sp,
            pc: 0,
            flags: nzcv << 28,
            q: saved.q,
            fpcr: saved.fpcr,
            fpsr: saved.fpsr,
            syndrome: None,
        };
        for offset in [offset, offset + 4] {
            let result = code.recover(offset as u32, &native, &saved, false).unwrap();
            assert_eq!(result.pc, pc);
            assert_eq!(result.gpr, saved.gpr);
            assert_eq!(result.q, saved.q);
            assert_eq!(result.flags, saved.flags | (nzcv << 28));
        }
    }
}

#[test]
fn exact_bit_branch_edges_keep_short_words_and_expand_only_out_of_range() {
    for backward in [false, true] {
        for (index, nonzero) in [(0, false), (63, true)] {
            for far in [false, true] {
                let site = if backward { 8192 } else { 0 };
                let destination = if backward { 0 } else { 8191 };
                let delta = (destination as i32 - site as i32) * 4;
                let mut input = vec![FILL; site.max(destination) + 1];
                input[site] = bit(5, index, nonzero, delta);
                if far {
                    input[1] = LOAD;
                }
                // 强制第三遍收短：邻接分支不应因另一个远跳而保守加长。
                if far && !backward {
                    input[2] = bit(5, 0, false, 4);
                }
                let code = a64(&input);
                let offset = (site + usize::from(far && backward)) * 4;
                if !far {
                    let original: Vec<_> =
                        input.iter().flat_map(|word| word.to_le_bytes()).collect();
                    assert_eq!(&code.code()[..original.len()], original);
                } else {
                    assert_eq!(word(&code, offset), bit(5, index, !nonzero, 8));
                    assert_eq!(
                        target(&code, offset + 4),
                        if backward { 0 } else { (destination + 2) * 4 }
                    );
                    recovery(&code, offset, (site * 4) as u64);
                    if !backward {
                        assert_eq!(word(&code, 16), input[2]);
                    }
                }
            }
        }
    }
}

#[test]
fn another_expansion_cannot_push_a_boundary_branch_out_of_range() {
    let mut input = vec![FILL; 8194];
    input[0] = bit(5, 0, false, 32764);
    input[2] = bit(5, 0, true, 32764);
    input[8192] = LOAD;
    let code = a64(&input);
    assert_eq!(word(&code, 0), bit(5, 0, true, 8));
    assert_eq!(word(&code, 12), bit(5, 0, false, 8));
    assert_eq!(target(&code, 4), 32772);
    assert_eq!(target(&code, 16), 32784);
}

#[test]
fn shortening_a_forward_branch_accounts_for_its_own_removed_word() {
    // ADD w16,w16,#1：读 Frame、ADD、32 位写回 Frame 的 MOV 与 STR，四条 native 指令。
    let mut input = vec![0x1100_0610; 2052];
    input[0] = bit(5, 0, false, 2049 * 4);
    input[1] = bit(5, 0, true, 2051 * 4 - 4);
    input[2049] = FILL;
    input[2050] = LOAD;
    input[2051] = FILL;
    registers::occupy_all_gprs(&mut input);
    let code = a64(&input);
    assert_eq!(word(&code, 0), bit(5, 0, false, 32764));
    assert_eq!(word(&code, 4), bit(5, 0, false, 8));
    assert_eq!(target(&code, 8), 32776);
}

#[test]
fn x64_parity_uses_the_same_real_distance_and_preserves_its_prefix() {
    for parity in [0x8a, 0x8b] {
        let program = |count: usize| {
            let mut bytes = vec![0x48, 0x01, 0xd8, 0x0f, parity]; // add rax,rbx; jp/jnp
            bytes.extend((count as i32 * 3).to_le_bytes());
            for _ in 0..=count {
                bytes.extend([0x48, 0x89, 0xd8]);
            } // mov rax,rbx
            compile(Isa::X64, bytes)
        };
        let site = |code: &Artifact| {
            code.code()
                .as_chunks::<4>()
                .0
                .iter()
                .position(|bytes| u32::from_le_bytes(*bytes) & 0x7e00_0000 == 0x3600_0000)
                .unwrap()
                * 4
        };
        let destination = |code: &Artifact, count: usize| {
            code.state_points()
                .iter()
                .find(|point| point.pc == shim::recovery::Pc::Guest(9 + count as u64 * 3))
                .unwrap()
                .start as usize
        };
        let empty = program(0);
        let overhead = destination(&empty, 0) - site(&empty);
        assert!(overhead.is_multiple_of(4));
        let near_count = (32764 - overhead) / 4;
        let mut prefix = Vec::new();
        for far in [false, true] {
            let count = near_count + usize::from(far);
            let code = program(count);
            let offset = site(&code);
            if far {
                assert_eq!(&code.code()[..offset], prefix);
                assert_eq!(word(&code, offset), bit(16, 0, parity == 0x8a, 8));
                assert_eq!(target(&code, offset + 4), destination(&code, count));
                assert_eq!(destination(&code, count) - offset, 32772);
            } else {
                prefix = code.code()[..offset].to_vec();
                assert_eq!(word(&code, offset), bit(16, 0, parity == 0x8b, 32764));
                assert_eq!(destination(&code, count) - offset, 32764);
            }
        }
    }
}

#[test]
fn expanded_conditional_targets_can_exceed_one_megabyte() {
    // Plain SP-based accesses use the hardware SP alignment check and have no
    // software fault branch; B.cond and CBZ cover the long-branch expansion.
    for branch in [0x5400_0000, 0x3400_0005] {
        let mut input = vec![0xf940_0630; 70002]; // ldr x16,[x17,#8]：保留寄存器展开。
        input[0] = branch | (70001 << 5);
        input[70001] = FILL;
        registers::occupy_all_gprs(&mut input);
        let code = a64(&input);
        let inverse = match branch {
            0x5400_0000 => 0x5400_0041,
            _ => 0x3500_0045,
        };
        assert_eq!(word(&code, 0), inverse);
        let destination = target(&code, 4);
        assert!(destination >= 1 << 20);
        assert!(
            code.state_points()
                .iter()
                .any(|point| point.start as usize == destination && !point.memory)
        );
        recovery(&code, 0, 0);
    }
}
