use super::*;
use crate::target::A64Features;

struct Fixture {
    saved: Frame,
    native: NativeState,
    target: Target,
}

impl Fixture {
    const LOW: u64 = 0x1020_3040_5060_7000;
    const HIGH: u64 = 0x8899_aabb_ccdd_ee00;
    const PC: u64 = 0x9400;

    fn new(isa: Isa) -> Self {
        let mut saved = Frame::new(isa);
        saved.gpr = std::array::from_fn(|index| 0xfeed_0000 + index as u64);
        saved.sp = 0x8000;
        saved.pc = 0x9100;
        saved.flags |= 0x0500_0400;
        saved.tls = [0x1111, 0x2222, 0x3333, 0x4444];
        saved.q = std::array::from_fn(|index| [0xa0 + index as u8; 16]);
        saved.fpcr = 0x0100_0000;
        saved.fpsr = 0x0800_0000;
        let mut native = NativeState {
            gpr: std::array::from_fn(|index| 0xabcd_0000 + index as u64),
            sp: 0xc000,
            pc: 0xc100,
            flags: 0xa000_0000,
            q: std::array::from_fn(|index| {
                let mut bytes = [0; 16];
                bytes[..8].copy_from_slice(&(Self::LOW | index as u64).to_le_bytes());
                bytes[8..].copy_from_slice(&(Self::HIGH | index as u64).to_le_bytes());
                bytes
            }),
            fpcr: 0x0080_0000,
            fpsr: 0x0000_0081,
            syndrome: Some(0x9600_004f),
        };
        if isa == Isa::X64 {
            native.gpr[19..23].fill(0);
        }
        let features = A64Features::new(false, false);
        Self {
            saved,
            native,
            target: Target::new(features, features).unwrap(),
        }
    }

    fn expected(&self, saved_vectors: u32) -> Frame {
        let mut expected = self.saved.clone();
        let registers = if self.saved.isa() == Isa::A64 { 31 } else { 16 };
        for index in 0..registers {
            if ![16, 17, 18, 27, 28].contains(&index) {
                expected.gpr[index] = self.native.gpr[index];
            }
        }
        expected.q = std::array::from_fn(|index| {
            if saved_vectors & (1u32 << index) != 0 || (self.saved.isa() == Isa::X64 && index >= 16)
            {
                self.saved.q[index]
            } else {
                self.native.q[index]
            }
        });
        if self.saved.isa() == Isa::A64 {
            expected.flags =
                (self.saved.flags & !Frame::NZCV_MASK) | (self.native.flags & Frame::NZCV_MASK);
            // The hardware SP carries window base + guest SP.
            expected.sp = self.native.sp.wrapping_sub(self.saved.window_base);
        }
        expected.fpcr = self.native.fpcr;
        expected.fpsr = self.native.fpsr;
        expected.pc = Self::PC;
        expected
    }

    fn recover(&self, layout: &Layout) -> Result<Frame, RecoveryError> {
        layout.recover(Pc::Guest(Self::PC), &self.native, &self.saved, self.target)
    }
}

#[test]
fn x64_vector_pure_commit_variants_update_architectural_state_without_scratch_leak() {
    let mut fixture = Fixture::new(Isa::X64);
    fixture.saved.q[2] = [0xff; 16];
    fixture.native.q[2] = [0x0f; 16];
    fixture.native.q[18] = [0xa5; 16];
    fixture.native.q[24] = [0x5a; 16];
    fixture.native.gpr[16] = 0xff21;
    fixture.native.gpr[25] = 0x1234_5678_9abc_def0;

    // FpResult：低 128 位 XMM + MXCSR（只 OR 低 6 位异常标志），不泄漏私有暂存 bank。
    let layout = Layout {
        complete_vector: Some(Box::new(VectorCompletion::FpResult {
            destination: 2,
            source: 18,
            status: Location::Hardware(16),
        })),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.q[2] = [0xa5; 16];
    expected.mxcsr |= 0x21;
    assert_eq!(fixture.recover(&layout).unwrap(), expected);
    assert_eq!(expected.q[16..], fixture.saved.q[16..]);

    // FpResult：256 位 VEX 提交高 128 位（destination >= 16）且不改 MXCSR。
    let layout = Layout {
        complete_vector: Some(Box::new(VectorCompletion::FpResult {
            destination: 18,
            source: 24,
            status: Location::Constant(0),
        })),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.q[18] = [0x5a; 16];
    assert_eq!(fixture.recover(&layout).unwrap(), expected);

    // ToInteger：32 位零扩展写入 GPR + MXCSR。
    let layout = Layout {
        complete_vector: Some(Box::new(VectorCompletion::ToInteger {
            destination: Register::Gpr(3),
            value: Location::Hardware(25),
            status: Location::Hardware(16),
            width: Width::Word,
        })),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.gpr[3] = 0x9abc_def0;
    expected.mxcsr |= 0x21;
    assert_eq!(fixture.recover(&layout).unwrap(), expected);

    // FlagsAndStatus：即使原生 x19–x22 仍残留旧延迟记录，也必须以已计算的 flags + MXCSR 提交并清零 deferred。
    fixture.native.gpr[19..23].copy_from_slice(&[
        1,
        2,
        u64::MAX,
        Binary::Sub.flag_tag(Width::Double),
    ]);
    fixture.native.gpr[25] = 0x245;
    let layout = Layout {
        preserve_deferred: true,
        complete_vector: Some(Box::new(VectorCompletion::FlagsAndStatus {
            flags: Location::Hardware(25),
            status: Location::Hardware(16),
        })),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.flags = 0x245;
    expected.deferred = [0; 4];
    expected.mxcsr |= 0x21;
    assert_eq!(fixture.recover(&layout).unwrap(), expected);
}

#[test]
fn preserved_fp_environment_uses_saved_locations_instead_of_changed_native_state() {
    let fixture = Fixture::new(Isa::X64);
    let layout = Layout {
        fpcr: Some(Location::Hardware(16)),
        fpsr: Some(Location::Hardware(17)),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.fpcr = fixture.native.gpr[16];
    expected.fpsr = fixture.native.gpr[17];
    assert_eq!(fixture.recover(&layout).unwrap(), expected);
}

#[test]
fn vector_lanes_cover_both_halves_and_all_native_vectors() {
    let fixture = Fixture::new(Isa::A64);
    for vector in 0..32 {
        for (lane, expected) in [(0, Fixture::LOW), (1, Fixture::HIGH)] {
            assert_eq!(
                Location::VectorLane { vector, lane }
                    .read(&fixture.native, &fixture.saved)
                    .unwrap(),
                expected | u64::from(vector)
            );
        }
    }
}

#[test]
fn borrowed_vectors_restore_gprs_and_tls_before_their_guest_q_values() {
    let fixture = Fixture::new(Isa::A64);
    let original = fixture.saved.clone();
    let vector = |vector, lane| Location::VectorLane { vector, lane };
    let layout = Layout {
        bindings: [(16, 31, 0), (17, 31, 1), (18, 29, 0), (27, 29, 1)]
            .map(|(register, vector, lane)| Binding {
                register: Register::Gpr(register),
                location: Location::VectorLane { vector, lane },
            })
            .to_vec(),
        tls: vec![
            (Tls::Tpidr, vector(31, 0)),
            (Tls::TpidrReadOnly, Location::Hardware(5)),
            (Tls::Fs, Location::Frame(Register::Gpr(16))),
            (Tls::Gs, vector(31, 1)),
        ],
        saved_vectors: (1 << 29) | (1 << 31),
        ..Layout::default()
    };
    let mut expected = fixture.expected(layout.saved_vectors);
    expected.gpr[16] = Fixture::LOW | 31;
    expected.gpr[17] = Fixture::HIGH | 31;
    expected.gpr[18] = Fixture::LOW | 29;
    expected.gpr[27] = Fixture::HIGH | 29;
    expected.tls = [
        Fixture::LOW | 31,
        fixture.native.gpr[5],
        fixture.saved.gpr[16],
        Fixture::HIGH | 31,
    ];
    assert_eq!(fixture.recover(&layout).unwrap(), expected);
    assert_eq!(fixture.saved, original);
}

#[test]
fn saved_vector_mask_preserves_all_other_architectural_state() {
    for isa in [Isa::A64, Isa::X64] {
        let fixture = Fixture::new(isa);
        let original = fixture.saved.clone();
        assert_eq!(Layout::default().saved_vectors, 0);
        assert!(Layout::default().tls.is_empty());
        for mask in [0, 1, 1 << 31, u32::MAX] {
            let layout = Layout {
                saved_vectors: mask,
                ..Layout::default()
            };
            assert_eq!(fixture.recover(&layout).unwrap(), fixture.expected(mask));
        }
        assert_eq!(fixture.saved, original);
    }
}

#[test]
fn invalid_vector_or_lane_is_rejected_for_gpr_and_tls_bindings() {
    let fixture = Fixture::new(Isa::A64);
    let original = fixture.saved.clone();
    for (vector, lane) in [(32, 0), (255, 1), (0, 2), (31, 255)] {
        let location = Location::VectorLane { vector, lane };
        for layout in [
            Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(16),
                    location,
                }],
                ..Layout::default()
            },
            Layout {
                tls: vec![(Tls::Tpidr, location)],
                ..Layout::default()
            },
        ] {
            assert_eq!(fixture.recover(&layout), Err(RecoveryError::Register));
            assert_eq!(fixture.saved, original);
        }
    }
}

#[test]
fn x64_atomic_retry_outcomes_restore_the_original_instruction() {
    // 原生 GPR 与入口 Frame 不同：前面的指令已在片段内改写它们。
    let fixture = Fixture::new(Isa::X64);
    let saved = fixture.saved.clone();
    let mut original = fixture.expected(0);
    original.pc = saved.pc;
    let next = saved.pc + 4;
    for outcome in [
        X64AtomicOutcome::Compare {
            actual: 25,
            expected: 17,
        },
        X64AtomicOutcome::Store { status: 16 },
    ] {
        let mut native = fixture.native.clone();
        native.gpr[25] = 1;
        native.gpr[17] = 2;
        native.gpr[16] = 1;
        let layout = Layout {
            complete_atomic: Some(Box::new(X64AtomicCompletion {
                pc: original.pc,
                next_pc: next,
                kind: X64AtomicKind::Xadd {
                    source: Register::Gpr(2),
                    old: 25,
                },
                outcome,
                width: Width::Word,
            })),
            ..Layout::default()
        };
        assert_eq!(
            layout
                .recover(Pc::Guest(next), &native, &saved, fixture.target)
                .unwrap(),
            original,
            "{outcome:?}"
        );
    }
}

#[test]
fn x64_atomic_commit_uses_actual_old_value_for_registers_and_flags() {
    let mut fixture = Fixture::new(Isa::X64);
    let mut saved = fixture.saved.clone();
    saved.gpr[2] = 0x1234_5678_9abc_def0;
    saved.flags = 0x202;
    saved.deferred = [0; 4];
    let next = saved.pc + 4;
    fixture.saved = saved.clone();
    let old = 0x8000_0000_dead_beef;
    for outcome in [
        X64AtomicOutcome::Compare {
            actual: 25,
            expected: 17,
        },
        X64AtomicOutcome::Store { status: 16 },
    ] {
        let mut native = fixture.native.clone();
        native.gpr[25] = old;
        native.gpr[17] = old;
        native.gpr[16] = 0;
        let input = native.gpr[2];
        let layout = Layout {
            complete_atomic: Some(Box::new(X64AtomicCompletion {
                pc: saved.pc,
                next_pc: next,
                kind: X64AtomicKind::Xadd {
                    source: Register::Gpr(2),
                    old: 25,
                },
                outcome,
                width: Width::Word,
            })),
            ..Layout::default()
        };
        let mut expected = fixture.expected(0);
        expected.gpr[2] = old as u32 as u64;
        expected.deferred = [
            old,
            input,
            old.wrapping_add(input) as u32 as u64,
            Binary::Add.flag_tag(Width::Word),
        ];
        expected.materialize_flags().unwrap();
        expected.pc = next;
        assert_eq!(
            layout
                .recover(Pc::Guest(next), &native, &saved, fixture.target)
                .unwrap(),
            expected,
            "{outcome:?}"
        );
    }

    let expected_rax = 0x1122_3344_5566_7788;
    saved.gpr[0] = !expected_rax;
    fixture.saved = saved.clone();
    fixture.native.gpr[0] = expected_rax;
    for (old, matches) in [(0xaaaa_aaaa_5566_7788, true), (0x5566_7789, false)] {
        let mut native = fixture.native.clone();
        native.gpr[26] = old;
        let layout = Layout {
            complete_atomic: Some(Box::new(X64AtomicCompletion {
                pc: saved.pc,
                next_pc: next,
                kind: X64AtomicKind::Cmpxchg { old: 26 },
                outcome: X64AtomicOutcome::Always,
                width: Width::Word,
            })),
            ..Layout::default()
        };
        let mut expected = fixture.expected(0);
        expected.gpr[0] = if matches { expected_rax } else { old };
        expected.deferred = [
            expected_rax,
            old,
            expected_rax.wrapping_sub(old) as u32 as u64,
            Binary::Sub.flag_tag(Width::Word),
        ];
        expected.materialize_flags().unwrap();
        expected.pc = next;
        assert_eq!(
            layout
                .recover(Pc::Guest(next), &native, &saved, fixture.target)
                .unwrap(),
            expected,
            "matches={matches}"
        );
    }
}

#[test]
fn atomic_bit_test_completion_replaces_an_existing_cf_patch() {
    let mut fixture = Fixture::new(Isa::X64);
    fixture.saved.flags = 0x202;
    fixture.saved.deferred = [1, 1, 0, Binary::Sub.flag_tag(Width::Double) | 0x3000];
    fixture.native.gpr[24] = 0;
    fixture.native.gpr[25] = 0;
    let next = fixture.saved.pc + 4;
    let layout = Layout {
        preserve_deferred: true,
        complete_atomic: Some(Box::new(X64AtomicCompletion {
            pc: fixture.saved.pc,
            next_pc: next,
            kind: X64AtomicKind::BitTest {
                old: 25,
                offset: 24,
            },
            outcome: X64AtomicOutcome::Always,
            width: Width::Double,
        })),
        ..Layout::default()
    };
    let mut expected = fixture.expected(0);
    expected.pc = next;
    expected.flags = 0x246; // SUB 1,1 的 PF/ZF 保留，第二次位测试的 CF 为零。
    expected.deferred = [0; 4];
    assert_eq!(fixture.recover(&layout).unwrap(), expected);
}

#[test]
fn complete_mmx_sets_architectural_ffff_exponent_bytes() {
    let mut fixture = Fixture::new(Isa::X64);
    fixture.saved.x87_status = 0x037f | (5 << 27) | (0xffff_u64 << 32);
    fixture.saved.x87[3] = [0x11; 16];
    fixture.native.q[15] = [
        0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x99,
        0x00,
    ];
    let layout = Layout {
        saved_vectors: 1 << 15,
        complete_mmx: Some(MmxCompletion {
            destination: Some(3),
            empty: false,
        }),
        ..Layout::default()
    };
    let recovered = fixture.recover(&layout).unwrap();
    assert_eq!((recovered.x87_status >> 27) & 7, 0);
    assert_eq!((recovered.x87_status >> 32) & 0xffff, 0);
    let mut expected_slot = [0u8; 16];
    expected_slot[..8].copy_from_slice(&0x1122_3344_5566_7788_u64.to_le_bytes());
    expected_slot[8..10].copy_from_slice(&0xffff_u16.to_le_bytes());
    assert_eq!(recovered.x87[3], expected_slot);
}

#[test]
fn complete_x87_recovers_write_swap_and_flags_and_status() {
    let mut fixture = Fixture::new(Isa::X64);
    fixture.native.gpr[26] = 5;
    fixture.native.gpr[23] = 0xc000_0000_0000_0000;
    fixture.native.gpr[24] = 0x3fff;
    fixture.native.gpr[25] = 0x023f | (5 << 27) | (0xf3ff_u64 << 32);
    let write_layout = Layout {
        complete_x87: Some(Box::new(X87Completion::WriteSlot {
            slot_reg: 26,
            sig_reg: 23,
            exp_reg: 24,
            status_reg: 25,
        })),
        ..Layout::default()
    };
    let recovered = fixture.recover(&write_layout).unwrap();
    assert_eq!(recovered.x87_status, fixture.native.gpr[25]);
    assert_eq!(
        &recovered.x87[5][..10],
        &[0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0x3f]
    );
    assert_eq!(&recovered.x87[5][10..], &[0; 6]);

    fixture.native.gpr[23] = 1;
    fixture.native.gpr[24] = 4;
    fixture.native.q[17] = [0x11; 16];
    fixture.native.q[18] = [0x22; 16];
    let swap_layout = Layout {
        complete_x87: Some(Box::new(X87Completion::SwapSlots {
            slot0_reg: 23,
            slot1_reg: 24,
            status_reg: 25,
        })),
        ..Layout::default()
    };
    let recovered = fixture.recover(&swap_layout).unwrap();
    assert_eq!(recovered.x87[1], [0x22; 16]);
    assert_eq!(recovered.x87[4], [0x11; 16]);

    fixture.native.gpr[24] = 0x246;
    let flags_layout = Layout {
        preserve_deferred: true,
        complete_x87: Some(Box::new(X87Completion::FlagsAndStatus {
            flags_reg: 24,
            status_reg: Some(25),
        })),
        ..Layout::default()
    };
    let recovered = fixture.recover(&flags_layout).unwrap();
    assert_eq!(recovered.flags, 0x246);
    assert_eq!(recovered.deferred, [0; 4]);
    assert_eq!(recovered.x87_status, fixture.native.gpr[25]);
}

#[test]
fn x87_cache_state_recovers_dirty_normal_zero_subnormal_inf_nan_and_popped() {
    let mut fixture = Fixture::new(Isa::X86);
    fixture.native.gpr[22] = 0;
    // 入口 TOP=3，槽 3(r=0)/4(r=1) 原为非空；r=0 弹栈变 EMPTY，r=1 写 -0.0，
    // r=2 写 1.5，r=3 写 f64 最小次正规 2^-1074，r=4 写 +Inf，r=5 写 sNaN(静默为 QNaN)。
    fixture.saved.x87_status = 0x027f | (1u64 << 25) | (3u64 << 27) | (0xfc3f_u64 << 32);
    let vals: [(usize, u64); 5] = [
        (20, (-0.0_f64).to_bits()),
        (21, 1.5_f64.to_bits()),
        (22, 1u64), // 2^-1074 subnormal
        (23, f64::INFINITY.to_bits()),
        (24, 0x7ff0_0000_0000_0001_u64), // sNaN -> QNaN
    ];
    for (q_idx, bits) in vals {
        fixture.native.q[q_idx][..8].copy_from_slice(&bits.to_le_bytes());
    }
    let layout = Layout {
        x87_cache: Some(X87CacheState {
            push_delta: 4, // new_top = (3 - 4) mod 8 = 7
            empty_mask: 1 << 0,
            clear_c1: true,
            dirty_regs: (1 << 4) | (2 << 8) | (3 << 12) | (4 << 16) | (5 << 20),
        }),
        ..Layout::default()
    };
    let recovered = fixture.recover(&layout).unwrap();
    assert_eq!((recovered.x87_status >> 27) & 7, 7);
    assert_eq!(recovered.x87_status & (1 << 25), 0);
    // r=0 -> phys 3: EMPTY(3)
    assert_eq!((recovered.x87_status >> (32 + 3 * 2)) & 3, 3);
    // r=1 -> phys 4: -0.0, TAG_ZERO(1)
    assert_eq!((recovered.x87_status >> (32 + 4 * 2)) & 3, 1);
    assert_eq!(
        &recovered.x87[4][..10],
        &[0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x80]
    );
    // r=2 -> phys 5: 1.5, TAG_VALID(0)
    assert_eq!((recovered.x87_status >> (32 + 5 * 2)) & 3, 0);
    assert_eq!(
        &recovered.x87[5][..10],
        &[0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0x3f]
    );
    // r=3 -> phys 6: 2^-1074 -> sig=1<<63, exp=15309=0x3bcd, TAG_VALID(0)
    assert_eq!((recovered.x87_status >> (32 + 6 * 2)) & 3, 0);
    assert_eq!(
        u64::from_le_bytes(recovered.x87[6][..8].try_into().unwrap()),
        1u64 << 63
    );
    assert_eq!(
        u16::from_le_bytes([recovered.x87[6][8], recovered.x87[6][9]]),
        15309
    );
    // r=4 -> phys 7: +Inf, TAG_SPECIAL(2)
    assert_eq!((recovered.x87_status >> (32 + 7 * 2)) & 3, 2);
    assert_eq!(
        u64::from_le_bytes(recovered.x87[7][..8].try_into().unwrap()),
        1u64 << 63
    );
    assert_eq!(
        u16::from_le_bytes([recovered.x87[7][8], recovered.x87[7][9]]),
        0x7fff
    );
    // r=5 -> phys 0: QNaN (bit 62 set), TAG_SPECIAL(2)
    assert_eq!((recovered.x87_status >> 32) & 3, 2);
    assert_eq!(
        u64::from_le_bytes(recovered.x87[0][..8].try_into().unwrap()),
        (1u64 << 63) | (1u64 << 62) | (1u64 << 11)
    );
    assert_eq!(
        u16::from_le_bytes([recovered.x87[0][8], recovered.x87[0][9]]),
        0x7fff
    );
}

#[test]
fn displaced_sp_recovers_a64_guest_sp_and_rejects_x86_family() {
    let mut fixture = Fixture::new(Isa::A64);
    fixture.saved.window_base = 0x0001_0000_0000;
    fixture.native.sp = fixture.saved.window_base + 0x4000;
    for delta in [-64_i64, 0, 128] {
        let layout = Layout {
            bindings: vec![Binding {
                register: Register::Sp,
                location: Location::DisplacedSp(delta),
            }],
            ..Layout::default()
        };
        let mut expected = fixture.expected(0);
        expected.sp = 0x4000_u64.wrapping_add_signed(delta);
        assert_eq!(fixture.recover(&layout).unwrap(), expected);
    }

    for isa in [Isa::X64, Isa::X86] {
        let fixture = Fixture::new(isa);
        let layout = Layout {
            bindings: vec![Binding {
                register: Register::Sp,
                location: Location::DisplacedSp(-16),
            }],
            ..Layout::default()
        };
        assert_eq!(fixture.recover(&layout), Err(RecoveryError::Operation));
    }
}
