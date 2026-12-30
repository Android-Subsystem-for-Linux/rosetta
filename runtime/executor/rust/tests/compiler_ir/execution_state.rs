use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ISA_X64, EXECUTION_RETURN, ExecutionConfig, ExecutionFloatingPoint,
    ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use shim::{
    execution::ExecutionBinding,
    frontend::{Block, DecodeError},
    ir::{ExitKind, Operation, Value},
    source::{Isa, Source},
    state::Frame,
    target::A64Features,
};

#[test]
fn state_views_restore_the_aapcs64_caller_and_export_x64_results() {
    let mut caller = Frame::new(Isa::A64);
    caller.pc = 0x7000;
    caller.sp = 0x9000;
    caller.gpr = std::array::from_fn(|index| 0xa000 + index as u64);
    caller.gpr[30] = 0x7400;
    caller.q = std::array::from_fn(|index| [index as u8 + 0x40; 16]);
    caller.tls = [0x100, 0x200, 0x300, 0x400];
    caller.flags = 0x6000_0000;
    caller.fpcr = 0x0040_0000;
    caller.fpsr = 0x0800_0001;
    let original = caller.clone();
    let registers = ExecutionRegisters {
        gpr: std::array::from_fn(|index| 0xb000 + index as u64),
        flags: 0x202,
        pc: 0x8000,
        vectors: std::array::from_fn(|index| [index as u8; 16]),
    };
    let segments = ExecutionSegments {
        fs: 0x1100,
        gs: 0x2200,
        selectors: [0x2b, 0x23, 0x2b, 0x2b, 0x53, 0x63],
        reserved: 0,
    };
    let floating = ExecutionFloatingPoint {
        status: 0x1234_ffff_0100_037f,
        selectors: 0x002b_0033,
        mxcsr: 0x5f80,
        ip: 0x1234,
        dp: 0x5678,
        values: std::array::from_fn(|index| [index as u8; 16]),
    };
    let view = ExecutionStateView {
        registers: 0x1000,
        segments: 0x2000,
        floating_point: 0x3000,
        flags: 0,
        doorbell: 0,
    };
    caller.begin_execution(view);
    caller.gpr[..16].copy_from_slice(&registers.gpr);
    caller.q = registers.vectors;
    caller.finish_execution(Isa::X64, registers.flags, registers.pc, segments, &floating);
    assert_eq!(caller.isa(), Isa::X64);
    assert_eq!(caller.execution_registers(), registers);
    assert_eq!(caller.execution_segments(), segments);
    assert_eq!(caller.execution_floating_point(), floating);
    assert_eq!(caller.tls[2..], [segments.fs, segments.gs]);
    caller.gpr[0] = 73;
    caller.pc += 6;
    let returned = caller.execution_registers();
    assert_eq!(returned.gpr[0], 73);
    assert_eq!(returned.pc, 0x8006);
    caller.resume_execution(1, 7);
    assert_eq!(caller.isa(), Isa::A64);
    assert_eq!((caller.pc, caller.sp), (original.gpr[30], original.sp));
    assert_eq!(caller.gpr[..2], [1, 7]);
    assert_eq!(caller.gpr[18..], original.gpr[18..]);
    assert_eq!(caller.tls, original.tls);
    assert_eq!(
        (caller.flags, caller.fpcr, caller.fpsr),
        (original.flags, original.fpcr, original.fpsr)
    );
    for (actual, expected) in caller.q[8..16].iter().zip(&original.q[8..16]) {
        assert_eq!(&actual[..8], &expected[..8]);
    }
}

#[test]
fn identical_bytes_do_not_grant_an_execution_entry_to_ordinary_source() {
    use asl_abi_shim::{
        EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, EXECUTION_ENTER_PACKED, EXECUTION_ISA_X86,
        EXECUTION_SYSCALL_RESTART, EXECUTION_SYSCALL_RESUME,
    };

    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        ..ExecutionConfig::default()
    };
    let binding = ExecutionBinding::at(0x1000, EXECUTION_ENTER as u64, &config).unwrap();
    assert_eq!(binding.return_address(), 0x1000 + EXECUTION_RETURN as u64);
    assert!(ExecutionBinding::at(0x1000, 28, &config).is_none());
    // 严格二元分区：bitmap == 0 时不绑定 EnterPacked；x86-only 仅绑定 Enter。
    assert!(ExecutionBinding::at(0x1000, EXECUTION_ENTER_PACKED as u64, &config).is_none());
    let x86_only = ExecutionConfig {
        isa: EXECUTION_ISA_X86,
        ..ExecutionConfig::default()
    };
    assert!(ExecutionBinding::at(0x1000, EXECUTION_ENTER as u64, &x86_only).is_some());
    for offset in [
        EXECUTION_RETURN,
        EXECUTION_SYSCALL_RESTART,
        EXECUTION_SYSCALL_RESUME,
        EXECUTION_CALL,
        EXECUTION_CALLBACK_RETURN,
        EXECUTION_ENTER_PACKED,
    ] {
        assert!(ExecutionBinding::at(0x1000, offset as u64, &x86_only).is_none());
    }
    let bitmap_cfg = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: 0x4000,
        ..ExecutionConfig::default()
    };
    assert!(ExecutionBinding::at(0x1000, EXECUTION_ENTER as u64, &bitmap_cfg).is_some());
    assert!(ExecutionBinding::at(0x1000, EXECUTION_ENTER_PACKED as u64, &bitmap_cfg).is_some());
    for offset in [
        EXECUTION_RETURN,
        EXECUTION_SYSCALL_RESTART,
        EXECUTION_SYSCALL_RESUME,
        EXECUTION_CALL,
        EXECUTION_CALLBACK_RETURN,
    ] {
        assert!(ExecutionBinding::at(0x1000, offset as u64, &bitmap_cfg).is_none());
    }

    let service = Source::for_execution_entry(0x1000, binding).unwrap();
    let ordinary = Source::new(Isa::A64, 0x1000, service.segments()[0].bytes()).unwrap();
    let features = A64Features::new(false, false);
    let service = Block::linear(service.clone(), features).unwrap();
    let ordinary = Block::linear(ordinary, features);
    assert!(matches!(
        service.instructions()[0].operation,
        Operation::Exit {
            kind: ExitKind::ExecutionEnter,
            target: Value::GuestPc(0x1000),
            ..
        }
    ));
    assert!(matches!(
        ordinary,
        Err(DecodeError::Invalid {
            isa: Isa::A64,
            pc: 0x1000
        })
    ));
    assert!(Block::scan(0x1004, service.source().clone(), features).is_err());
}

#[test]
fn exit_kind_accepts_variable_x86_lengths_for_undefined_and_unsupported() {
    for kind in [
        ExitKind::UndefinedInstruction,
        ExitKind::UnsupportedInstruction,
    ] {
        assert!(ExitKind::decode(kind.encode(0)).is_err());
        assert!(ExitKind::decode(kind.encode(16)).is_err());
        for length in 1..=15 {
            assert_eq!(ExitKind::decode(kind.encode(length)), Ok((kind, length)));
        }
    }
}
