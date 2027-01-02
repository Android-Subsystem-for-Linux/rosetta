use super::*;
use crate::{
    backend::Compiler,
    ir::{Binary, Flags, Register, Tls, Value, Width},
    recovery::{
        BinaryCompletion, Binding, Location, VectorCompletion, X64AtomicCompletion, X64AtomicKind,
        X64AtomicOutcome, X64FlagsResult,
    },
    source::Source,
    target::A64Features,
};

#[test]
fn compact_recovery_round_trips_all_points_and_layouts() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let words = [0x9100_0400u32, 0xb940_0020, 0x8b01_0000, 0xd65f_03c0];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let artifact = Compiler::compile(
        Source::new(Isa::A64, 0x55_1000_2000, bytes).unwrap(),
        target,
    )
    .unwrap();
    let encoded = artifact.encode_recovery().unwrap();
    let decoded = RecoveryTable::decode(artifact.entry(), &encoded).unwrap();
    assert_eq!(decoded.state_points(), artifact.state_points());
    assert_eq!(decoded.layouts(), artifact.layouts());
    let saved = Frame::new(Isa::A64);
    let native = NativeState {
        gpr: [0; 31],
        sp: 0,
        pc: 0,
        flags: 0,
        q: [[0; 16]; 32],
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    for point in artifact.state_points() {
        let expected = artifact
            .recover(point.start, &native, &saved, point.memory)
            .unwrap();
        let (actual, memory) = decoded
            .recover(Isa::A64, target, point.start, &native, &saved, point.memory)
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(memory, point.memory);
    }
}

#[test]
fn compact_layout_rebases_every_guest_pc_field_and_rejects_overflow() {
    let origin = 0x10_0000u64;
    let shifted = 0x90_0000u64;
    let delta = shifted - origin;
    let layout = Layout {
        bindings: vec![
            Binding {
                register: Register::Gpr(30),
                location: Location::GuestPc(origin + 0x14),
            },
            Binding {
                register: Register::Gpr(0),
                location: Location::Constant(0xdead_beef),
            },
        ],
        tls: vec![(Tls::Fs, Location::GuestPc(origin - 0x40))],
        saved_vectors: 0b101,
        complete_binary: Some(Box::new(BinaryCompletion {
            kind: Binary::Add,
            destination: Some(Register::Gpr(1)),
            left: Location::GuestPc(origin + 0x20),
            right: Location::Hardware(2),
            width: Width::Double,
            flags: Flags::Preserve,
        })),
        complete_vector: Some(Box::new(VectorCompletion::FlagsAndStatus {
            flags: Location::GuestPc(origin + 0x30),
            status: Location::GuestPc(origin + 0x34),
        })),
        complete_x87: None,
        x87_cache: None,
        complete_mmx: None,
        complete_atomic: Some(Box::new(X64AtomicCompletion {
            pc: origin + 0x10,
            next_pc: origin + 0x18,
            kind: X64AtomicKind::Binary {
                kind: Binary::Add,
                right: Value::GuestPc(origin + 0x24),
                old: 4,
            },
            outcome: X64AtomicOutcome::Always,
            width: Width::Double,
        })),
        fpcr: Some(Location::GuestPc(origin + 0x40)),
        fpsr: Some(Location::GuestPc(origin + 0x44)),
        preserve_deferred: true,
        fault_flags: Some(5),
        x64_flags: Some(Box::new(X64FlagsResult {
            kind: Binary::Sub,
            width: Width::Double,
            result: Location::GuestPc(origin + 0x50),
            right: Location::GuestPc(origin + 0x58),
        })),
    };
    let points = vec![
        StatePoint {
            start: 0,
            end: 4,
            pc: Pc::Guest(origin),
            layout: 0,
            memory: false,
            clear_vectors: 0,
        },
        StatePoint {
            start: 4,
            end: 12,
            pc: Pc::Guest(origin + 4),
            layout: 0,
            memory: true,
            clear_vectors: 0b11,
        },
        StatePoint {
            start: 16,
            end: 20,
            pc: Pc::TargetConstant(origin + 0x100),
            layout: 0,
            memory: false,
            clear_vectors: 0,
        },
    ];
    let encoded = RecoveryTable::encode(origin, &points, &[layout]).unwrap();
    let rebased = RecoveryTable::decode(shifted, &encoded).unwrap();
    assert_eq!(rebased.state_points()[0].pc, Pc::Guest(shifted));
    assert_eq!(rebased.state_points()[1].pc, Pc::Guest(shifted + 4));
    assert_eq!(
        rebased.state_points()[2].pc,
        Pc::TargetConstant(shifted + 0x100)
    );
    let decoded = &rebased.layouts()[0];
    assert_eq!(
        decoded.bindings[0].location,
        Location::GuestPc(origin + 0x14 + delta)
    );
    assert_eq!(
        decoded.bindings[1].location,
        Location::Constant(0xdead_beef)
    );
    assert_eq!(decoded.tls[0].1, Location::GuestPc(origin - 0x40 + delta));
    assert_eq!(
        decoded.complete_binary.as_deref().unwrap().left,
        Location::GuestPc(origin + 0x20 + delta)
    );
    assert!(matches!(
        decoded.complete_vector.as_deref(),
        Some(VectorCompletion::FlagsAndStatus { flags, status })
            if *flags == Location::GuestPc(origin + 0x30 + delta)
                && *status == Location::GuestPc(origin + 0x34 + delta)
    ));
    let atomic = decoded.complete_atomic.as_deref().unwrap();
    assert_eq!(atomic.pc, origin + 0x10 + delta);
    assert_eq!(atomic.next_pc, origin + 0x18 + delta);
    assert!(matches!(
        atomic.kind,
        X64AtomicKind::Binary { right: Value::GuestPc(pc), .. } if pc == origin + 0x24 + delta
    ));
    assert_eq!(decoded.fpcr, Some(Location::GuestPc(origin + 0x40 + delta)));
    assert_eq!(decoded.fpsr, Some(Location::GuestPc(origin + 0x44 + delta)));
    let flags = decoded.x64_flags.as_deref().unwrap();
    assert_eq!(flags.result, Location::GuestPc(origin + 0x50 + delta));
    assert_eq!(flags.right, Location::GuestPc(origin + 0x58 + delta));

    // 负偏移（tls = -0x40）在入口 0x20 处下溢必须报错。
    assert_eq!(
        RecoveryTable::decode(0x20, &encoded).err(),
        Some(RecoveryError::Encoding)
    );

    // 编码侧相对偏移超出 i64 范围同样对称报错。
    let overflow_layout = Layout {
        bindings: vec![Binding {
            register: Register::Gpr(0),
            location: Location::GuestPc(u64::MAX),
        }],
        ..Layout::default()
    };
    let single_point = [StatePoint {
        start: 0,
        end: 4,
        pc: Pc::Guest(0),
        layout: 0,
        memory: false,
        clear_vectors: 0,
    }];
    assert_eq!(
        RecoveryTable::encode(0, &single_point, &[overflow_layout]).err(),
        Some(RecoveryError::Encoding)
    );
}
