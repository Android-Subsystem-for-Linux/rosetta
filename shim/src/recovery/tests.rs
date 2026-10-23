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
            if saved_vectors & (1u32 << index) != 0 {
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
