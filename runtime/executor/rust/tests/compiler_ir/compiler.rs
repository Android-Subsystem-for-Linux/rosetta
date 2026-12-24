use shim::target::{A64Features, Target};
use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::*,
    source::{Isa, Source},
    state::Frame,
};

#[test]
fn source_identity_is_isa_and_exact_bytes() {
    let source = Source::new(Isa::X64, 4095, &[0x66, 0xb8, 0x34, 0x12][..]).unwrap();
    assert_eq!(source.end(), 4099);
    assert_eq!(
        source.bytes_at(4095),
        Some([0x66, 0xb8, 0x34, 0x12].as_slice())
    );
    assert_ne!(
        source.bytes_at(4095),
        Some([0x66, 0xb8, 0x34, 0x13].as_slice())
    );
    assert!(Source::new(Isa::A64, 4095, &[0; 4][..]).is_err());
    assert!(Source::new(Isa::A64, 4096, &[0; 3][..]).is_err());
}

#[test]
fn variable_length_instruction_can_cross_a_page() {
    let instruction = frontend::decode(
        Isa::X64,
        &[0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8],
        4095,
        A64Features::new(false, false),
    )
    .unwrap();
    assert_eq!(instruction.length, 10);
    assert_eq!(instruction.next_pc(), 4105);
    assert!(matches!(
        instruction.operation,
        Operation::Move {
            source: Value::Immediate(0x0807_0605_0403_0201),
            ..
        }
    ));
    assert!(matches!(
        frontend::decode(
            Isa::X64,
            &[0x48, 0xb8, 1],
            4095,
            A64Features::new(false, false)
        ),
        Err(DecodeError::Truncated { .. })
    ));
}

#[test]
fn x64_tls_and_rip_relative_addresses_are_logical() {
    let instruction = frontend::decode(
        Isa::X64,
        &[0x64, 0x48, 0x8b, 0x05, 1, 0, 0, 0],
        0x1000,
        A64Features::new(false, false),
    )
    .unwrap();
    let Operation::Load { address, .. } = instruction.operation else {
        panic!("not load")
    };
    let MemoryAddress::Offset(address) = address else {
        panic!("not offset")
    };
    assert_eq!(address.base, Value::GuestPc(0x1008));
    assert_eq!(address.segment, Some(Tls::Fs));
    assert_eq!(address.displacement, 1);
}

#[test]
fn unknown_legal_instructions_do_not_silently_fall_back() {
    assert!(matches!(
        frontend::decode(
            Isa::X64,
            &[0x0f, 0x01, 0xc1],
            0,
            A64Features::new(false, false)
        ),
        Err(DecodeError::Unsupported { .. })
    ));
    // 原始 SVC 不得进入 A64 直通路径。
    assert!(matches!(
        frontend::decode(
            Isa::A64,
            &0xd400_0001u32.to_le_bytes(),
            0,
            A64Features::new(false, false)
        )
        .unwrap()
        .operation,
        Operation::Exit {
            kind: ExitKind::Syscall,
            ..
        }
    ));
    // 未提供 PAuth 时交付 guest SIGILL，不借用宿主认证密钥或杀死执行端。
    assert!(matches!(
        frontend::decode(
            Isa::A64,
            &0xdac1_0230u32.to_le_bytes(),
            0,
            A64Features::new(false, false)
        )
        .unwrap()
        .operation,
        Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(0),
            condition: None,
        }
    ));
}

#[test]
fn a64_retains_simple_words_and_x64_branches_are_direct() {
    let source = Source::new(Isa::A64, 0x1000, &0x8b01_0000u32.to_le_bytes()[..]).unwrap();
    let artifact = Compiler::compile(
        source,
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(&artifact.code()[..4], &0x8b01_0000u32.to_le_bytes());
    let source = Source::new(
        Isa::X64,
        0x1000,
        &[0x48, 0x01, 0xd8, 0x48, 0x83, 0xe9, 1, 0x75, 0xf7][..],
    )
    .unwrap();
    let artifact = Compiler::compile(
        source,
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap()
        .with_x64_address_width(shim::target::X64AddressWidth::Bits48),
    )
    .unwrap();
    assert_eq!(artifact.instruction_count(), 3);
    // 没有 BL/BLR/SVC；回边直接留在这份发射物里。
    for word in artifact.code().as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*word);
        assert_ne!(word & 0xfc00_0000, 0x9400_0000);
        assert_ne!(word & 0xffff_fc1f, 0xd63f_0000);
        assert_ne!(word & 0xffe0_001f, 0xd400_0001);
    }
}

#[test]
fn deferred_flags_preserve_control_bits() {
    let mut state = Frame::new(Isa::X64);
    state.flags = 0x202;
    for (left, right, result, tag, expected) in [
        (u64::MAX, 1, 0, 25, 0x257),
        (0, 1, u64::MAX, 26, 0x297),
        (0x7fff_ffff, 1, 0x8000_0000, 17, 0xa96),
        (1, 1, 0, 18, 0x246),
    ] {
        state.deferred = [left, right, result, tag];
        state.materialize_flags().unwrap();
        assert_eq!(state.flags, expected);
        assert_eq!(state.deferred, [0; 4]);
    }
}

#[test]
fn a64_simple_arithmetic_and_addressing_do_not_add_moves() {
    for (word, expected) in [
        (0xf100_0442u32, vec![0xf100_0442]),
        (0xf940_0420, vec![0x8b01_0370, 0xf940_0600]),
    ] {
        let source = Source::new(Isa::A64, 0, &word.to_le_bytes()[..]).unwrap();
        let code = Compiler::compile(
            source,
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        let words: Vec<_> = code
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .take(expected.len())
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(words, expected);
    }
}

#[test]
fn exit_descriptor_rejects_unknown_bits_and_keeps_instruction_length() {
    let value = ExitKind::Syscall.encode(4);
    assert_eq!(ExitKind::decode(value).unwrap(), (ExitKind::Syscall, 4));
    assert_eq!(ExitKind::recover_pc(value, 0x1004).unwrap(), 0x1000);
    assert!(ExitKind::decode(value | (1 << 48)).is_err());
    assert!(ExitKind::decode(255).is_err());
    assert!(ExitKind::decode(ExitKind::Syscall.encode(0)).is_err());
    assert!(ExitKind::decode(ExitKind::Jump.encode(16)).is_err());
    assert_eq!(
        ExitKind::recover_pc(ExitKind::StackAlignment.encode(4), 0x1000).unwrap(),
        0x1000
    );
    assert!(ExitKind::decode(ExitKind::StackAlignment.encode(0)).is_err());
}

#[test]
fn sp_based_accesses_keep_their_original_encoding_and_hardware_alignment_check() {
    // The hardware SP carries window base + guest SP for the whole native call,
    // so SP-based accesses stay verbatim; SCTLR_EL1.SA0 checks the original SP.
    for words in [
        vec![0xf940_03e0, 0x9100_43ff, 0xf940_03e2], // ldr; add sp,#16; ldr
        vec![0xf940_03e0, 0x9100_07ff, 0xf940_03e2], // ldr; add sp,#1; ldr
        vec![0xf940_03e0, 0x8b30_63ff, 0xf940_03e2], // ldr; add sp,sp,x16; ldr
        vec![0xb500_0040, 0xf940_03e0, 0xf900_03e1], // cbnz; ldr; str
    ] {
        let accesses: Vec<u32> = words
            .iter()
            .copied()
            .filter(|word| word & 0xffc0_03e0 == 0xf940_03e0 || word & 0xffc0_03e0 == 0xf900_03e0)
            .collect();
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes).unwrap(),
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        let emitted: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert!(
            !emitted.iter().any(|word| word & 0xff00_001f == 0xb500_0011),
            "no software SP alignment guard"
        );
        for access in accesses {
            assert!(emitted.contains(&access), "{access:08x} kept verbatim");
        }
    }
}
