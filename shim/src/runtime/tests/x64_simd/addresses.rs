use super::recovery::Probe;
use super::*;

#[test]
fn aligned_moves_and_legacy_arithmetic_fault_before_any_unaligned_memory_access() {
    for probe in Probe::all().into_iter().filter(|p| p.aligned) {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, probe.bytes);
        for offset in 1..16 {
            let mut actual = state(&fixture);
            actual.gpr[3] = SLOT + offset;
            let mut expected = actual.clone();
            expected.exit = ExitKind::X64GeneralProtection.encode(probe.bytes.len() as u8);
            let memory = fixture.bytes();
            fixture
                .memory
                .protect(SLOT as usize, 4096, libc::PROT_NONE)
                .unwrap();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("alignment #GP");
            };
            fixture
                .memory
                .protect(SLOT as usize, 4096, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap();
            assert_eq!(
                (fault.signal(), fault.code()),
                (libc::SIGSEGV, libc::SI_KERNEL)
            );
            assert_eq!(actual, expected, "{} offset={offset}", probe.name);
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn scalar_and_vector_memory_preserve_rip_sib_segments_and_address_override() {
    for (width, prefix, opcode) in [(4, 0x66, 0x6e), (8, 0xf3, 0x7e), (16, 0xf3, 0x6f)] {
        let mut rip = vec![prefix, 0x0f, opcode, 0x15];
        rip.extend(((SLOT as i64 - (PC + 8) as i64) as i32).to_le_bytes());
        load(&rip, width, |_| {});
        let sib = [prefix, 0x0f, opcode, 0x54, 0x83, 0xf8]; // xmm2,[rbx+rax*4-8]
        load(&sib, width, |state| {
            state.gpr[0] = 3;
            state.gpr[3] = SLOT - 4;
        });
        for (segment, slot) in [(0x64, 2), (0x65, 3)] {
            for address32 in [false, true] {
                let mut bytes = vec![segment];
                if address32 {
                    bytes.push(0x67);
                }
                bytes.extend([prefix, 0x0f, opcode, 0x13]);
                load(&bytes, width, |state| {
                    state.gpr[3] = SLOT - 0x2000;
                    if address32 {
                        state.gpr[3] |= 0xdead_beef_0000_0000;
                    }
                    state.tls[slot] = 0x2000;
                });
            }
        }
    }
}

fn load(bytes: &[u8], width: usize, configure: impl FnOnce(&mut Frame)) {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, bytes);
    let input = vector(3, 0xc7);
    fixture.write_bytes(SLOT as usize, &input);
    let memory = fixture.bytes();
    let mut actual = state(&fixture);
    configure(&mut actual);
    let mut expected = finish(&actual, bytes.len());
    expected.q[2] = [0; 16];
    expected.q[2][..width].copy_from_slice(&input[..width]);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected, "{bytes:02x?}");
    assert_eq!(fixture.bytes(), memory);
}

#[test]
fn noncanonical_vector_addresses_keep_general_and_stack_fault_classes() {
    for (bytes, base, kind, signal) in [
        (
            &[0xf3, 0x0f, 0x6f, 0x13][..],
            3,
            ExitKind::X64GeneralProtection,
            libc::SIGSEGV,
        ),
        (
            &[0xf3, 0x0f, 0x6f, 0x14, 0x24][..],
            4,
            ExitKind::X64StackFault,
            libc::SIGBUS,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        let mut actual = state(&fixture);
        actual.gpr[base] = 1 << 47;
        let mut expected = actual.clone();
        expected.exit = kind.encode(bytes.len() as u8);
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("canonical fault");
        };
        assert_eq!((fault.signal(), fault.code()), (signal, libc::SI_KERNEL));
        assert_eq!(actual, expected);
    }
}
