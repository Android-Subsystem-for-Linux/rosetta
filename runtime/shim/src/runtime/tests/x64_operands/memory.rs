use super::*;
use crate::runtime::memory::Reservation;
use extension::Extension;

#[derive(Clone, Copy, Debug)]
pub(super) enum Transfer {
    Load {
        destination: Lane,
        extension: Extension,
    },
    Store {
        source: Lane,
    },
}

#[derive(Debug)]
pub(super) struct MemoryCase {
    pub name: String,
    pub bytes: Vec<u8>,
    pub base: u8,
    /// 有效地址是基址寄存器加这个位移。
    pub displacement: u64,
    pub transfer: Transfer,
}

impl MemoryCase {
    pub fn all() -> Vec<Self> {
        let mut cases = Self::high_bytes();
        cases.extend(Self::extensions());
        cases.extend(Self::ordinary_loads());
        cases.extend(Self::rex_bytes());
        cases.extend(Self::displaced_bases());
        cases
    }

    fn high_bytes() -> Vec<Self> {
        let mut cases = Vec::new();
        for register in 0..4 {
            for base in [register, (register + 1) % 4] {
                for store in [false, true] {
                    let lane = Lane::high(register);
                    let transfer = if store {
                        Transfer::Store { source: lane }
                    } else {
                        Transfer::Load {
                            destination: lane,
                            extension: Extension {
                                from: 8,
                                to: 8,
                                signed: false,
                            },
                        }
                    };
                    cases.push(Self {
                        name: format!("high-{register}-base-{base}-store-{store}"),
                        bytes: vec![
                            if store { 0x88 } else { 0x8a },
                            (lane.encoded() << 3) | base,
                        ],
                        base,
                        displacement: 0,
                        transfer,
                    });
                }
            }
        }
        cases
    }

    fn extensions() -> Vec<Self> {
        let mut cases = Vec::new();
        for extension in Extension::cases() {
            for (destination, base) in [(0, 0), (0, 3), (8, 13), (15, 4)] {
                cases.push(Self {
                    name: format!("{extension:?}-dst-{destination}-base-{base}"),
                    bytes: extension.bytes(destination, Lane::low(base), true),
                    base,
                    displacement: 0,
                    transfer: Transfer::Load {
                        destination: Lane::low(destination),
                        extension,
                    },
                });
            }
        }
        cases
    }

    fn ordinary_loads() -> Vec<Self> {
        let mut cases = Vec::new();
        for bits in [32, 64] {
            for (destination, base) in [(0, 0), (1, 0), (0, 1), (15, 3), (8, 8), (8, 13), (15, 4)] {
                let mut bytes = Lane::prefixes(bits, Lane::low(destination), Lane::low(base));
                bytes.extend([
                    0x8b,
                    (if base & 7 == 5 { 0x40 } else { 0 }) | ((destination & 7) << 3) | (base & 7),
                ]);
                if base & 7 == 4 {
                    bytes.push(0x24);
                }
                if base & 7 == 5 {
                    bytes.push(0);
                }
                cases.push(Self {
                    name: format!("mov-{bits}-dst-{destination}-base-{base}"),
                    bytes,
                    base,
                    displacement: 0,
                    transfer: Transfer::Load {
                        destination: Lane::low(destination),
                        extension: Extension {
                            from: bits,
                            to: bits,
                            signed: false,
                        },
                    },
                });
            }
        }
        cases
    }

    fn rex_bytes() -> Vec<Self> {
        let mut cases = Vec::new();
        for store in [false, true] {
            for (prefix, base) in [(0x40, 0), (0x41, 8)] {
                let lane = Lane::low(4);
                cases.push(Self {
                    name: format!("rex-spl-base-{base}-store-{store}"),
                    bytes: vec![prefix, if store { 0x88 } else { 0x8a }, 0x20],
                    base,
                    displacement: 0,
                    transfer: if store {
                        Transfer::Store { source: lane }
                    } else {
                        Transfer::Load {
                            destination: lane,
                            extension: Extension {
                                from: 8,
                                to: 8,
                                signed: false,
                            },
                        }
                    },
                });
            }
        }
        cases
    }

    /// `mov reg,[reg+0x10]`：目的就是带位移的基址，Rn 是 B + 基址而不是基址本身。
    fn displaced_bases() -> Vec<Self> {
        let mut cases = Vec::new();
        for bits in [32, 64] {
            for register in [0, 5, 8, 13] {
                let mut bytes = Lane::prefixes(bits, Lane::low(register), Lane::low(register));
                bytes.extend([0x8b, 0x40 | ((register & 7) << 3) | (register & 7), 0x10]);
                cases.push(Self {
                    name: format!("mov-{bits}-dst-base-{register}-plus-16"),
                    bytes,
                    base: register,
                    displacement: 0x10,
                    transfer: Transfer::Load {
                        destination: Lane::low(register),
                        extension: Extension {
                            from: bits,
                            to: bits,
                            signed: false,
                        },
                    },
                });
            }
        }
        cases
    }

    pub fn input(&self, base: u64, address: u64) -> Frame {
        let mut state = initial();
        state.window_base = base;
        state.gpr[self.base as usize] = address - self.displacement;
        state
    }

    pub fn expected(&self, before: &Frame, value: u64) -> Frame {
        let mut state = after(before, &self.bytes);
        if let Transfer::Load {
            destination,
            extension,
        } = self.transfer
        {
            destination.write(&mut state, extension.to, extension.value(value));
        }
        state
    }

    pub fn from(&self) -> u8 {
        match self.transfer {
            Transfer::Load { extension, .. } => extension.from,
            Transfer::Store { .. } => 8,
        }
    }

    pub fn values(&self) -> [u64; 5] {
        let sign = 1u64 << (self.from() - 1);
        [0, 1, sign - 1, sign, u64::MAX >> (64 - self.from())]
    }

    pub fn committed_bytes(&self, before: &Frame, memory: &mut [u8]) {
        if let Transfer::Store { source } = self.transfer {
            memory[(before.gpr[self.base as usize] + self.displacement) as usize] =
                source.read(before, 8) as u8;
        }
    }

    pub fn memory_end(&self, artifact: &Artifact) -> usize {
        let points: Vec<_> = artifact
            .state_points()
            .iter()
            .filter(|point| point.memory)
            .collect();
        assert_eq!(points.len(), 1, "{}", self.name);
        let point = points[0];
        assert_eq!(point.end - point.start, 4);
        assert_eq!(point.pc, crate::recovery::Pc::Guest(PC));
        let word = u32::from_le_bytes(
            artifact.code()[point.start as usize..point.end as usize]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            word & 0x3a00_0000,
            0x3800_0000,
            "integer memory opcode {word:08x}"
        );
        assert!(
            matches!((word >> 5) & 31, 16 | 27),
            "guest address base {word:08x}"
        );
        assert_eq!(8 << (word >> 30), u32::from(self.from()));
        let opc = match self.transfer {
            Transfer::Store { .. } => 0,
            Transfer::Load { extension, .. }
                if extension.signed && extension.to > extension.from =>
            {
                if extension.to == 64 {
                    2
                } else {
                    3
                }
            }
            Transfer::Load { .. } => 1,
        };
        assert_eq!((word >> 22) & 3, opc, "{} word={word:08x}", self.name);
        if let Transfer::Load {
            destination,
            extension,
        } = self.transfer
        {
            let rt = word & 31;
            let rn = (word >> 5) & 31;
            let rm = (word >> 16) & 31;
            let register_offset = word & 0x3b20_0c00 == 0x3820_0800;
            // A64 abort may make a non-address load destination UNKNOWN. A full-width
            // destination that is not an address input is rewritten by the retry;
            // partial destinations and address inputs need a scratch or a real Rn/Rm alias,
            // except a full-width base that the fault rebuilds from an Rn holding B + base.
            let wide = !destination.high && extension.to >= 32;
            let full = wide && destination.register != self.base;
            let rebuilt = wide && rn == 16 && !register_offset;
            assert!(
                rt == 17
                    || rt == rn
                    || register_offset && rt == rm
                    || (full || rebuilt) && rt == u32::from(destination.register),
                "{} unsafe direct fault destination: {word:08x}",
                self.name
            );
        }
        point.end as usize
    }
}

#[test]
fn partial_and_extending_memory_moves_preserve_full_frame_and_old_address() {
    let mut thread = ExecutionThread::new().unwrap();
    let mut memory = Bytes([0xa5; 65536]);
    let base = memory.as_mut_ptr() as u64;
    let mut arena = Arena::new(1 << 20).unwrap();
    for case in MemoryCase::all() {
        let compiled = artifact(&case.bytes);
        case.memory_end(&compiled);
        let code = arena.publish(&compiled).unwrap();
        for address in [0x123, 0x180, 0x7f10, 0x8010, 0xff10] {
            for value in case.values() {
                let length = case.from() as usize / 8;
                memory[address..address + length].copy_from_slice(&value.to_le_bytes()[..length]);
                let mut state = case.input(base, address as u64);
                let expected = case.expected(&state, value);
                let mut expected_memory = memory.to_vec();
                case.committed_bytes(&state, &mut expected_memory);
                // SAFETY: The aligned owned byte array contains the full transfer and is
                // exclusively borrowed by this finite fragment until it returns.
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, base) }.unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{}",
                    case.name
                );
                assert_frame(&state, &expected, 0);
                assert_eq!(&memory[..], expected_memory, "{}", case.name);
            }
        }
    }
}

#[test]
fn partial_destination_and_aliased_address_remain_original_on_real_fault() {
    let mut memory = Reservation::new(65536).unwrap();
    memory
        .protect(0, memory.capacity(), libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let page = memory.page_size();
    let address = page as u64 + 0x180;
    let mut arena = Arena::new(1 << 20).unwrap();
    for case in MemoryCase::all() {
        let compiled = artifact(&case.bytes);
        case.memory_end(&compiled);
        let code = arena.publish(&compiled).unwrap();
        // SAFETY: The fixture owns this writable byte range and guest execution is stopped.
        unsafe { ((memory.base() + address) as *mut u64).write_unaligned(0x8877_6655_4433_2280) };
        let mut state = case.input(memory.base(), address);
        let before = state.clone();
        // SAFETY: The complete owned reservation is readable before protection changes.
        let mut expected_memory =
            unsafe { std::slice::from_raw_parts(memory.base() as *const u8, memory.capacity()) }
                .to_vec();
        memory.protect(page, page, libc::PROT_NONE).unwrap();
        // SAFETY: Reservation retains the protected range; the managed runtime captures its fault.
        let stop = unsafe { thread.run(&code, &mut state, memory.base()) }.unwrap();
        memory
            .protect(page, page, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        let Stop::Fault(fault) = stop else {
            panic!("{} expected fault, got {stop:?}", case.name)
        };
        assert_eq!(
            (fault.signal(), fault.address()),
            (libc::SIGSEGV, address),
            "{}",
            case.name
        );
        assert!(fault.native_pc.is_some());
        assert_frame(&state, &before, 0);
        // SAFETY: All pages have their original readable permissions and execution has stopped.
        assert_eq!(
            unsafe { std::slice::from_raw_parts(memory.base() as *const u8, memory.capacity()) },
            expected_memory
        );
        let value = 0x8877_6655_4433_2280 & (u64::MAX >> (64 - case.from()));
        let expected = case.expected(&before, value);
        case.committed_bytes(&before, &mut expected_memory);
        // SAFETY: The same full window is writable again and the original snippet terminates.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, memory.base()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_frame(&state, &expected, 0);
        // SAFETY: The retry is stopped, leaving exclusive access to the readable reservation.
        assert_eq!(
            unsafe { std::slice::from_raw_parts(memory.base() as *const u8, memory.capacity()) },
            expected_memory
        );
    }
}
