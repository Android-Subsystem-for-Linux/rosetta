use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Extension {
    pub from: u8,
    pub to: u8,
    pub signed: bool,
}

impl Extension {
    pub fn cases() -> Vec<Self> {
        let mut cases = Vec::new();
        for (from, to) in [(8, 16), (8, 32), (8, 64), (16, 16), (16, 32), (16, 64)] {
            for signed in [false, true] {
                cases.push(Self { from, to, signed });
            }
        }
        cases.extend([
            Self {
                from: 32,
                to: 64,
                signed: true,
            },
            Self {
                from: 32,
                to: 32,
                signed: true,
            },
        ]);
        cases
    }

    pub fn bytes(self, destination: u8, source: Lane, memory: bool) -> Vec<u8> {
        let mut bytes = Lane::prefixes(self.to, Lane::low(destination), source);
        if !memory
            && self.from == 8
            && !source.high
            && source.register >= 4
            && !bytes.last().is_some_and(|byte| byte & 0xf0 == 0x40)
        {
            bytes.push(0x40);
        }
        if self.from == 32 {
            bytes.push(0x63);
        } else {
            bytes.extend([
                0x0f,
                match (self.signed, self.from) {
                    (false, 8) => 0xb6,
                    (false, 16) => 0xb7,
                    (true, 8) => 0xbe,
                    (true, 16) => 0xbf,
                    other => panic!("invalid extension {other:?}"),
                },
            ]);
        }
        let mode = if memory && source.encoded() == 5 {
            0x40
        } else if memory {
            0
        } else {
            0xc0
        };
        bytes.push(mode | ((destination & 7) << 3) | source.encoded());
        if memory && source.encoded() == 4 {
            bytes.push(0x24);
        }
        if memory && source.encoded() == 5 {
            bytes.push(0);
        }
        bytes
    }

    pub fn value(self, raw: u64) -> u64 {
        if !self.signed {
            return raw;
        }
        match self.from {
            8 => raw as u8 as i8 as i64 as u64,
            16 => raw as u16 as i16 as i64 as u64,
            32 => raw as u32 as i32 as i64 as u64,
            other => panic!("invalid signed width {other}"),
        }
    }

    pub fn inputs(self) -> [u64; 5] {
        let sign = 1u64 << (self.from - 1);
        [0, 1, sign - 1, sign, (1u64 << self.from) - 1]
    }
}

#[test]
fn zero_and_sign_extension_keep_destination_width_and_all_other_state() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut count = 0;
    for case in Extension::cases() {
        for destination in [0, 3, 4, 8, 15] {
            let sources: Vec<_> = [0, 1, 3, 4, 7, 8, 15]
                .into_iter()
                .map(Lane::low)
                .chain(
                    (0..if case.from == 8 && case.to != 64 && destination < 8 {
                        4
                    } else {
                        0
                    })
                        .map(Lane::high),
                )
                .collect();
            for source in sources {
                let bytes = case.bytes(destination, source, false);
                let code = executable(Isa::X64, &bytes);
                for value in case.inputs() {
                    let mut state = initial();
                    source.write(&mut state, case.from, value);
                    if case.from == 32 {
                        state.gpr[source.register as usize] |= 0xfedc_ba98_0000_0000;
                    }
                    let value = case.value(source.read(&state, case.from));
                    let mut expected = after(&state, &bytes);
                    Lane::low(destination).write(&mut expected, case.to, value);
                    // SAFETY: The finite extending register move has no guest memory access.
                    assert_eq!(
                        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_frame(&state, &expected, 0);
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 extending register moves: {count} complete-Frame vectors");
}

#[test]
fn rex_w_turns_the_ah_encoding_into_spl_for_extending_moves() {
    let mut thread = ExecutionThread::new().unwrap();
    for (opcode, signed) in [(0xb6, false), (0xbe, true)] {
        let bytes = [0x48, 0x0f, opcode, 0xc4];
        let code = executable(Isa::X64, &bytes);
        let mut state = initial();
        Lane::high(0).write(&mut state, 8, 0x11);
        Lane::low(4).write(&mut state, 8, 0x80);
        let mut expected = after(&state, &bytes);
        expected.gpr[0] = if signed { 0xffff_ffff_ffff_ff80 } else { 0x80 };
        // SAFETY: Native SP is independent of x64 RSP and this fragment touches no memory.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_frame(&state, &expected, 0);
    }
}

#[test]
fn movsxd_operand_override_copies_low_sixteen_and_rex_w_takes_priority() {
    let mut thread = ExecutionThread::new().unwrap();
    for (destination, source) in [(0, 1), (1, 1), (8, 15)] {
        let mut bytes = Lane::prefixes(16, Lane::low(destination), Lane::low(source));
        bytes.extend([0x63, 0xc0 | ((destination & 7) << 3) | (source & 7)]);
        let code = executable(Isa::X64, &bytes);
        let mut state = initial();
        state.gpr[source as usize] = 0xfedc_ba98_8765_8023;
        let mut expected = after(&state, &bytes);
        Lane::low(destination).write(&mut expected, 16, 0x8023);
        // SAFETY: This finite register-copy instruction touches no guest memory.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_frame(&state, &expected, 0);
    }
    let bytes = [0x66, 0x48, 0x63, 0xc1];
    let code = executable(Isa::X64, &bytes);
    let mut state = initial();
    state.gpr[1] = 0x1234_5678_8000_8023;
    let mut expected = after(&state, &bytes);
    expected.gpr[0] = 0xffff_ffff_8000_8023;
    // SAFETY: Both prefixes are consumed by a finite register-only instruction.
    assert_eq!(
        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_frame(&state, &expected, 0);
}
