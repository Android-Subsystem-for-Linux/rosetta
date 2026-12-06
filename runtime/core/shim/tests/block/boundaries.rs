use super::super::*;

#[test]
fn original_syscall_and_typed_undefined_instruction_remain_guest_events() {
    for (word, expected) in [
        (0xd400_0001, ExitKind::Syscall),
        (0x8803_7c03, ExitKind::UndefinedInstruction),
        (0xffff_ffff, ExitKind::UndefinedInstruction),
        (0xdac1_0230, ExitKind::UndefinedInstruction),
    ] {
        let block = complete(0x1000, &[LOAD, word]);
        assert_eq!(block.instructions().len(), 2);
        assert!(
            matches!(block.instructions()[1].operation, Operation::Exit { kind, .. } if kind == expected),
            "{word:08x}"
        );
    }
}

#[test]
fn original_control_boundaries_remain_original_operations() {
    for (word, expected) in [
        (0xd61f_0200, ExitKind::Jump), // BR X16, including a CAS failure tail call.
        (0x9400_0001, ExitKind::Call),
        (RET, ExitKind::Return),
    ] {
        let block = complete(0x1000, &[LOAD, word]);
        assert!(
            matches!(block.instructions()[1].operation, Operation::Exit { kind, .. } if kind == expected)
        );
    }
}

#[test]
fn instruction_maintenance_keeps_its_real_operation_with_an_active_monitor() {
    use shim::ir::{BarrierOp, CacheOp};

    let isb = complete(0x1000, &[LOAD, 0xd503_3fdf, RET]);
    assert!(matches!(
        isb.instructions()[1].operation,
        Operation::Barrier {
            kind: BarrierOp::Isb,
            ..
        }
    ));
    // IC 与 ISB 都不结束区域：IC 行由后续 DSB 交付。
    let ic = complete(0x1000, &[LOAD, 0xd50b_7520, 0xd503_3fdf, RET]);
    assert!(matches!(
        ic.instructions()[1].operation,
        Operation::Cache {
            kind: CacheOp::InvalidateInstruction,
            ..
        }
    ));
    // These assertions preserve ISA boundaries; they do not prove progress after
    // a cold dispatch clears the monitor before a later STXR.
}

#[test]
fn budget_and_guest_address_overflow_remain_explicit_boundaries() {
    assert!(matches!(
        Block::scan(
            0x1000,
            source(0x1000, &[LOAD, 0x1400_1000]),
            A64Features::new(false, false)
        ),
        Err(DecodeError::Unsupported { .. })
    ));
    assert!(Source::new(Isa::A64, u64::MAX - 3, LOAD.to_le_bytes().as_slice()).is_err());
}

#[test]
fn closed_monitor_can_leave_for_ordinary_cold_work() {
    for word in [RET, 0xd400_0001, 0xd503_3fdf] {
        let block = complete(0x1000, &[LOAD, STORE, word]);
        assert_eq!(block.instructions().len(), 3);
    }
}
