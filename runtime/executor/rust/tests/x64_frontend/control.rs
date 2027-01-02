//! x86 near 控制转移的独立编码向量；执行与故障验证由 runtime 设备测试完成。
use shim::{
    backend::Compiler,
    frontend,
    ir::{
        Address, AddressIndex, AddressWidth, Condition, ExitKind, Extend, Operand, Operation,
        Register, Tls, Value, Width, X87Operation,
    },
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

const PC: u64 = 0x1003;

fn decode(bytes: &[u8]) -> shim::ir::Instruction {
    frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).unwrap()
}

#[test]
fn pause_is_a_yield_hint_and_plain_nop_padding_stays_nop() {
    // F3 90 是自旋循环里的 PAUSE；3E 90 / 90 是编译器常用的填充 NOP。
    assert_eq!(decode(&[0xf3, 0x90]).operation, Operation::Pause);
    assert_eq!(decode(&[0x3e, 0x90]).operation, Operation::Nop);
    assert_eq!(decode(&[0x90]).operation, Operation::Nop);
}

#[test]
fn cpuid_decodes_to_the_runtime_feature_operation() {
    assert_eq!(decode(&[0x0f, 0xa2]).operation, Operation::X64Cpuid);
}

#[test]
fn rdtsc_decodes_to_the_shared_counter_operation() {
    assert_eq!(decode(&[0x0f, 0x31]).operation, Operation::X64Rdtsc);
}

#[test]
fn x87_environment_decodes_control_status_init_and_wait() {
    let address = Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    };
    for (bytes, store, environment) in [
        (&[0xd9, 0x3b][..], true, false),
        (&[0xd9, 0x2b][..], false, false),
        (&[0xd9, 0x33][..], true, true),
        (&[0xd9, 0x23][..], false, true),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::X64FpControl {
                store,
                environment,
                size16: false,
                address,
            }
        );
    }
    for (bytes, store) in [
        (&[0x0f, 0xae, 0x1b][..], true),
        (&[0x0f, 0xae, 0x13][..], false),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::X64Mxcsr { store, address }
        );
    }
    assert_eq!(
        decode(&[0xdd, 0x3b]).operation,
        Operation::X64FpStatus {
            destination: None,
            address: Some(address),
        }
    );
    assert_eq!(
        decode(&[0xdf, 0xe0]).operation,
        Operation::X64FpStatus {
            destination: Some(Register::Gpr(0)),
            address: None,
        }
    );
    assert_eq!(decode(&[0xdb, 0xe3]).operation, Operation::X64FpInit);
    assert_eq!(decode(&[0xd9, 0xd0]).operation, Operation::Nop);
    assert_eq!(
        decode(&[0x9b]).operation,
        Operation::X87(X87Operation::Wait)
    );
}

#[test]
fn endbr64_is_a_nop_when_cet_is_not_exposed() {
    assert_eq!(decode(&[0xf3, 0x0f, 0x1e, 0xfa]).operation, Operation::Nop);
}

#[test]
fn disabled_shadow_stack_reads_are_nops_but_other_f3_forms_are_rejected() {
    for bytes in [
        &[0xf3, 0x48, 0x0f, 0x1e, 0xc9][..],
        &[0xf3, 0x0f, 0x1e, 0xc9][..],
    ] {
        assert_eq!(decode(bytes).operation, Operation::Nop);
    }
    for bytes in [
        &[0xf3, 0x0f, 0x1e, 0x09][..],
        &[0xf3, 0x0f, 0x1e, 0xc0][..],
        &[0xf3, 0x0f, 0x1e, 0xd1][..],
        &[0xf3, 0x66, 0x0f, 0x1e, 0xc9][..],
    ] {
        assert!(frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).is_err());
    }
}

#[test]
fn relative_and_register_calls_keep_their_actual_instruction_lengths() {
    for (bytes, target) in [
        (vec![0xe8, 0x10, 0, 0, 0], Value::Immediate(PC + 21)),
        (vec![0xe8, 0xfb, 0xff, 0xff, 0xff], Value::Immediate(PC)),
        // SysV AMD64 General-Dynamic TLS: data16 data16 rex.W call rel32（libstdc++ __tls_get_addr）
        (
            vec![0x66, 0x66, 0x48, 0xe8, 0x18, 0x7b, 0xfc, 0xff],
            Value::Immediate((PC + 8).wrapping_add(-230_632i64 as u64)),
        ),
        (
            vec![0x66, 0x48, 0xe8, 0x10, 0, 0, 0],
            Value::Immediate(PC + 7 + 0x10),
        ),
        (vec![0xff, 0xd0], Value::Register(Register::Gpr(0))),
        (
            vec![0x66, 0x48, 0xff, 0xd0],
            Value::Register(Register::Gpr(0)),
        ),
        (
            vec![0x66, 0x49, 0xff, 0xd0],
            Value::Register(Register::Gpr(8)),
        ),
        (vec![0xff, 0xd4], Value::Register(Register::Gpr(4))),
        (vec![0x41, 0xff, 0xd7], Value::Register(Register::Gpr(15))),
    ] {
        let instruction = decode(&bytes);
        assert_eq!(instruction.length as usize, bytes.len());
        assert_eq!(
            instruction.operation,
            Operation::X64Call {
                target: Operand::Value(target)
            }
        );
    }
}

#[test]
fn memory_calls_keep_effective_addresses_in_the_multi_effect_operation() {
    let cases = [
        (
            vec![0xff, 0x54, 0x24, 0xf8],
            Address {
                base: Value::Register(Register::Gpr(4)),
                index: None,
                displacement: -8,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0xff, 0x54, 0x4c, 8],
            Address {
                base: Value::Register(Register::Gpr(4)),
                index: Some(AddressIndex {
                    register: Register::Gpr(1),
                    extend: Extend::Lsl,
                    shift: 1,
                }),
                displacement: 8,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0xff, 0x15, 0xf0, 0xff, 0xff, 0xff],
            Address {
                base: Value::GuestPc(PC + 6),
                index: None,
                displacement: -16,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0x64, 0x67, 0xff, 0x50, 0x10],
            Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 16,
                address_width: AddressWidth::Bits32,
                segment: Some(Tls::Fs),
            },
        ),
        (
            vec![0x65, 0xff, 0x10],
            Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: Some(Tls::Gs),
            },
        ),
    ];
    for (bytes, address) in cases {
        let instruction = decode(&bytes);
        assert_eq!(instruction.length as usize, bytes.len());
        assert_eq!(
            instruction.operation,
            Operation::X64Call {
                target: Operand::Memory(address)
            }
        );
    }
}

#[test]
fn counter_branches_select_rcx_or_ecx_without_touching_flags() {
    for (bytes, width, target) in [
        (&[0xe3, 0x05][..], Width::Double, PC + 7),
        (&[0x67, 0xe3, 0x05][..], Width::Word, PC + 8),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                condition: Some(Condition::Zero {
                    register: Register::Gpr(1),
                    width,
                    nonzero: false,
                }),
            }
        );
    }
}

#[test]
fn branch_prefixes_preserve_indirect_jump_and_call_targets() {
    let instruction = decode(&[0xf2, 0xff, 0x25, 0xf0, 0xff, 0xff, 0xff]);
    assert_eq!(instruction.length, 7);
    assert_eq!(
        instruction.operation,
        Operation::X64Jump {
            target: Operand::Memory(Address {
                base: Value::GuestPc(PC + 7),
                index: None,
                displacement: -16,
                address_width: AddressWidth::Bits64,
                segment: None,
            })
        }
    );
    assert_eq!(
        decode(&[0xf3, 0xff, 0xd0]).operation,
        Operation::X64Call {
            target: Operand::Value(Value::Register(Register::Gpr(0)))
        }
    );
}

#[test]
fn returns_keep_an_unsigned_stack_adjustment() {
    for (bytes, pop_bytes) in [
        (vec![0xc3], 0),
        (vec![0xc2, 0, 0], 0),
        (vec![0xc2, 0, 0x80], 0x8000),
        (vec![0xc2, 0xff, 0xff], 0xffff),
        (vec![0x67, 0xc3], 0),
        (vec![0xf3, 0xc3], 0),
        (vec![0xf2, 0xc3], 0),
        (vec![0x66, 0x48, 0xc3], 0),
        (vec![0x66, 0x48, 0xc2, 0x08, 0x00], 8),
        (vec![0xf2, 0xc2, 0xff, 0xff], 0xffff),
    ] {
        let instruction = decode(&bytes);
        assert_eq!(instruction.length as usize, bytes.len());
        assert_eq!(instruction.operation, Operation::X64Return { pop_bytes });
    }
}

#[test]
fn far_operand_size_and_lock_forms_do_not_silently_become_near_transfers() {
    for bytes in [
        &[0xff, 0x18][..],
        &[0x9a, 0, 0, 0, 0, 0, 0][..],
        &[0xcb][..],
        &[0xca, 8, 0][..],
        &[0x66, 0xe8, 0x10, 0, 0, 0][..],
        &[0x48, 0x66, 0xe8, 0x10, 0, 0, 0][..],
        &[0x66, 0xff, 0xd0][..],
        &[0x66, 0x41, 0xff, 0xd0][..],
        &[0x66, 0xc3][..],
        &[0x66, 0xc2, 8, 0][..],
        &[0x48, 0x66, 0xc3][..],
        &[0xf0, 0xff, 0xd0][..],
        &[0xf0, 0xc3][..],
        &[0xf3, 0xc2, 8, 0][..],
    ] {
        assert!(
            frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).is_err(),
            "bytes={bytes:02x?}"
        );
    }
}

#[test]
fn call_and_return_emit_recoverable_guest_memory_effects_and_ras_links() {
    for lse in [false, true] {
        let features = A64Features::new(false, lse);
        let target = Target::new(features, features)
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48);
        for (bytes, accesses, call, direct_call) in [
            (&[0xe8, 0x10, 0, 0, 0][..], 1, true, true),
            (&[0xff, 0xd4][..], 1, true, false),
            (&[0xff, 0x54, 0x24, 0xf8][..], 2, true, false),
            (&[0xc3][..], 1, false, false),
            (&[0xc2, 0xff, 0xff][..], 1, false, false),
        ] {
            let artifact =
                Compiler::compile(Source::new(Isa::X64, PC, bytes).unwrap(), target).unwrap();
            inspect_memory(&artifact, accesses, call);
            let words: Vec<u32> = artifact
                .code()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_le_bytes(*word))
                .collect();
            let has_bl = words.iter().any(|&w| w & 0xfc00_0000 == 0x9400_0000);
            let has_blr = words.iter().any(|&w| w == 0xd63f_0220);
            let has_ret = words.iter().any(|&w| w == 0xd65f_03c0);
            if call && direct_call {
                assert!(has_bl && !has_blr, "direct CALL must emit BL: {words:08x?}");
            } else if call {
                assert!(
                    has_blr && !has_bl,
                    "indirect CALL must emit BLR x17: {words:08x?}"
                );
            } else {
                assert!(
                    has_ret && !has_bl && !has_blr,
                    "RET must emit RET without BL/BLR: {words:08x?}"
                );
            }
        }
    }
}

/// 压栈与普通 store 相同只有一条 STR，不做跨页写权限探测。
fn inspect_memory(artifact: &shim::backend::Artifact, accesses: usize, call: bool) {
    let mut data = 0;
    let mut push_end = None;
    for point in artifact.state_points().iter().filter(|point| point.memory) {
        assert_eq!(point.pc, Pc::Guest(PC));
        let words: Vec<_> = artifact.code()[point.start as usize..point.end as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        match words.as_slice() {
            [0xf824_6b71] => {
                data += 1;
                push_end = Some(point.end);
            } // STR X17,[X27,X4].
            [0xf85f_8217] => data += 1, // LDUR X23,[X16,#-8].
            [0xf864_6b77] => data += 1, // LDR X23,[X27,X4].
            other => panic!("unaccounted memory sequence {other:08x?}"),
        }
    }
    assert_eq!(data, accesses);
    let commit = artifact
        .state_points()
        .iter()
        .find(|point| {
            matches!(
                point.pc,
                Pc::Target | Pc::TargetRegister(_) | Pc::TargetConstant(_)
            )
        })
        .unwrap();
    if call {
        assert_eq!(
            Some(commit.start),
            push_end,
            "only the real return-address STR commits CALL"
        );
    } else {
        assert_eq!(push_end, None);
    }
}

#[test]
fn constant_memory_call_addresses_have_no_runtime_calculation_or_range_branch() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for (pc, bytes, relocatable) in [
        (PC, vec![0xff, 0x15, 0xf7, 0xf3, 0xff, 0xff], true),
        (PC, vec![0xff, 0x14, 0x25, 0, 4, 0, 0], false),
        (
            0x1_0000_1003,
            vec![0x67, 0xff, 0x15, 0xf6, 0xf3, 0xff, 0xff],
            false,
        ),
    ] {
        let artifact =
            Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target).unwrap();
        let load = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        // RIP 相对地址发出 48 位可重定位 MOVZ+MOVK+MOVK，绝对地址发出单条 MOVZ；普通 load 之前均无围栏或范围分支。
        let expected: &[u32] = if relocatable {
            &[0xd280_8010, 0xf2a0_0010, 0xf2c0_0010, 0xf870_6b77]
        } else {
            &[0xd280_8010, 0xf870_6b77]
        };
        let words: Vec<_> = artifact.code()[..load.end as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(
            words.as_slice(),
            expected,
            "constant target slot at pc={pc:#x}"
        );
    }
}

#[test]
fn noncanonical_constant_memory_call_never_emits_a_guest_access() {
    let features = A64Features::new(false, false);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let target = Target::new(features, features)
            .unwrap()
            .with_x64_address_width(width);
        let edge = 1u64 << (width.bits() - 1);
        for (pc, displacement) in [
            (edge - 8, 2i32),
            (edge - 8, -2),
            (0u64.wrapping_sub(edge), -10),
        ] {
            let mut bytes = vec![0xff, 0x15];
            bytes.extend(displacement.to_le_bytes());
            let artifact =
                Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target).unwrap();
            // 块尾 Fallthrough 也按已提交目标恢复；CALL 本身不访存也不提交。
            assert!(artifact.state_points().iter().all(|point| !point.memory));
            let first_target = artifact
                .state_points()
                .iter()
                .find(|point| point.pc == Pc::Target)
                .map(|point| point.start);
            let first_exit = artifact
                .state_points()
                .iter()
                .find(|point| point.pc == Pc::Exit)
                .map(|point| point.start);
            assert!(first_exit < first_target || first_target.is_none());
        }
    }
}
