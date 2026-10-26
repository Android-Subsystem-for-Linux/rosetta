use super::*;

fn execute(bytes: &[u8], case: Case, slot: u64, configure: impl FnOnce(&mut Frame)) {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.publish(Fixture::artifact(PC, bytes, Fixture::x64_target(case.lse)));
    let old = 0x8000_0000_dead_beef;
    fixture.write(slot, old);
    let mut before = case.input(&fixture, slot, 0x1234_5678_9abc_def0);
    configure(&mut before);
    let (expected, result) = case.expected(&before, old, bytes.len());
    let mut memory = fixture.bytes();
    let width = usize::from(case.bits / 8);
    memory[slot as usize..slot as usize + width].copy_from_slice(&result.to_le_bytes()[..width]);
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{bytes:02x?}"
    );
    assert_eq!(state, expected, "{bytes:02x?}");
    assert_eq!(fixture.bytes(), memory, "{bytes:02x?}");
}

#[test]
fn all_gpr_destinations_and_address_aliases_use_the_old_inputs() {
    for bits in [8, 16, 32, 64] {
        for op in OPERATIONS {
            for index in 0..16 {
                for form in [Form::MemoryLeft, Form::MemoryRight] {
                    let case = Case {
                        op,
                        bits,
                        form,
                        lane: Lane::low(index),
                        lse: false,
                    };
                    execute(&case.bytes(), case, SLOT + 1, |state| {
                        // RBX同时是寻址基址和操作数时，源值必须取该旧地址的相应位宽。
                        state.gpr[3] = SLOT + 1;
                    });
                }
            }
        }
    }
    let case = Case {
        op: Alu::Add,
        bits: 8,
        form: Form::MemoryRight,
        lane: Lane::high(0),
        lse: false,
    };
    execute(&[0x02, 0x20], case, SLOT + 1, |state| {
        state.gpr[0] = SLOT + 1;
    }); // ADD AH,[RAX].
    let case = Case {
        op: Alu::Sub,
        bits: 64,
        form: Form::MemoryRight,
        lane: Lane::low(2),
        lse: false,
    };
    execute(&[0x48, 0x2b, 0x54, 0x93, 0xf8], case, SLOT, |state| {
        state.gpr[2] = 3;
        state.gpr[3] = SLOT - 4;
    }); // SUB RDX,[RBX+RDX*4-8].
}

#[test]
fn rip_relative_fs_gs_and_address_size_keep_the_full_effective_address() {
    let case = Case {
        op: Alu::Add,
        bits: 64,
        form: Form::MemoryRight,
        lane: Lane::low(2),
        lse: false,
    };
    let slot = SLOT + 1;
    let mut bytes = vec![0x48, 0x03, 0x15];
    bytes.extend(((slot as i64 - (PC + 7) as i64) as i32).to_le_bytes());
    execute(&bytes, case, slot, |_| {});
    for (prefix, tls) in [(0x64, 2), (0x65, 3)] {
        for address32 in [false, true] {
            let mut bytes = vec![prefix];
            if address32 {
                bytes.push(0x67);
            }
            bytes.extend([0x48, 0x03, 0x13]);
            execute(&bytes, case, slot, |state| {
                state.gpr[3] = slot - 0x1000;
                if address32 {
                    state.gpr[3] |= 0xdead_beef_0000_0000;
                }
                state.tls[tls] = 0x1000;
            });
        }
    }
    execute(&[0x67, 0x48, 0x03, 0x13], case, slot, |state| {
        state.gpr[3] = 0xdead_beef_0000_0000 | slot;
    });
}

#[test]
fn noncanonical_general_and_stack_addresses_fault_before_the_read() {
    for (bytes, base, kind, signal) in [
        (
            &[0x48, 0x03, 0x13][..],
            3,
            ExitKind::X64GeneralProtection,
            libc::SIGSEGV,
        ),
        (
            &[0x48, 0x03, 0x14, 0x24][..],
            4,
            ExitKind::X64StackFault,
            libc::SIGBUS,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        let mut before = fixture.state(PC, 0x10000);
        before.gpr[base] = 1 << 47;
        let mut expected = before.clone();
        expected.exit = kind.encode(bytes.len() as u8);
        let memory = fixture.bytes();
        let mut state = before;
        let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
            panic!("expected address fault")
        };
        assert_eq!(fault.signal(), signal);
        assert_eq!(fault.code(), libc::SI_KERNEL);
        assert_eq!(state, expected);
        assert_eq!(fixture.bytes(), memory);
    }
}
