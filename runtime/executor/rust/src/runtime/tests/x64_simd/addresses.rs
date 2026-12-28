use super::recovery::Probe;
use super::*;

#[test]
fn aligned_moves_and_legacy_arithmetic_fault_before_any_unaligned_memory_access() {
    for probe in Probe::all().filter(|p| p.aligned) {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, probe.bytes);
        for offset in 1..16 {
            let mut actual = state(&fixture);
            actual.gpr[3] = SLOT + offset;
            let mut expected = actual.clone();
            expected.exit = ExitKind::X64GeneralProtection.encode(probe.bytes.len() as u8);
            let memory = fixture.bytes();
            let page = fixture.memory.page_size();
            let guard_page = SLOT as usize & !(page - 1);
            fixture
                .memory
                .protect(guard_page, page, libc::PROT_NONE)
                .unwrap();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("alignment #GP");
            };
            fixture
                .memory
                .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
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

/// 不检查对齐的访存把基址、按宽度缩放或不缩放的索引与位移直接编码进 SIMD 访存。
#[test]
fn unaligned_vector_memory_folds_index_and_displacement_into_the_access() {
    // xmm2 的 ModRM 与其后的 SIB/位移，以及使地址为 SLOT 的 RAX、RBX。
    let forms: [(&[u8], u64, u64); 7] = [
        (&[0x14, 0x03], 8, SLOT - 8),                       // [rbx+rax]
        (&[0x14, 0x83], 2, SLOT - 8),                       // [rbx+rax*4]
        (&[0x14, 0xc3], 1, SLOT - 8),                       // [rbx+rax*8]
        (&[0x53, 0x40], 0, SLOT - 0x40),                    // [rbx+0x40]
        (&[0x53, 0xf0], 0, SLOT + 0x10),                    // [rbx-0x10]
        (&[0x93, 0xf0, 0x07, 0x00, 0x00], 0, SLOT - 0x7f0), // [rbx+0x7f0]
        (&[0x54, 0xc3, 0x18], 1, SLOT - 0x20),              // [rbx+rax*8+0x18]
    ];
    // movd/movq/movdqu 的读与写。
    for (width, load_opcode, store_opcode) in [
        (4, [0x66, 0x0f, 0x6e], [0x66, 0x0f, 0x7e]),
        (8, [0xf3, 0x0f, 0x7e], [0x66, 0x0f, 0xd6]),
        (16, [0xf3, 0x0f, 0x6f], [0xf3, 0x0f, 0x7f]),
    ] {
        for (operand, rax, rbx) in forms {
            let configure = |state: &mut Frame| {
                state.gpr[0] = rax;
                state.gpr[3] = rbx;
            };
            load(&[&load_opcode[..], operand].concat(), width, configure);
            store(&[&store_opcode[..], operand].concat(), width, configure);
        }
    }
}

fn store(bytes: &[u8], width: usize, configure: impl FnOnce(&mut Frame)) {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, bytes);
    let mut actual = state(&fixture);
    configure(&mut actual);
    let expected = finish(&actual, bytes.len());
    let mut memory = fixture.bytes();
    memory[SLOT as usize..][..width].copy_from_slice(&actual.q[2][..width]);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected, "{bytes:02x?}");
    assert_eq!(fixture.bytes(), memory, "{bytes:02x?}");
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
