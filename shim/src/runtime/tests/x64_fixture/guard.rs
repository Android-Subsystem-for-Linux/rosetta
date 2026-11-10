use super::*;
use crate::runtime::tests::context_faults::native::{self, Access, Observation};
use std::os::fd::{AsFd, OwnedFd};

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime::tests) enum FaultPage {
    ReadOnly,
    NoAccess,
    EndOfFile,
}

#[derive(Debug)]
pub(in crate::runtime::tests) enum Guard {
    Permission {
        offset: usize,
        page: usize,
        protection: i32,
    },
    EndOfFile {
        offset: usize,
        page: usize,
        file: OwnedFd,
    },
}

impl Guard {
    pub fn new(memory: &mut Reservation, offset: usize, kind: FaultPage) -> Self {
        let page = memory.page_size();
        match kind {
            FaultPage::ReadOnly | FaultPage::NoAccess => Self::Permission {
                offset,
                page,
                protection: if matches!(kind, FaultPage::ReadOnly) {
                    libc::PROT_READ
                } else {
                    libc::PROT_NONE
                },
            },
            FaultPage::EndOfFile => {
                let file = rustix::fs::memfd_create(
                    c"shim-x64-stack-eof",
                    rustix::fs::MemfdFlags::CLOEXEC,
                )
                .unwrap();
                rustix::fs::ftruncate(&file, page as u64).unwrap();
                // SAFETY: Guest execution is stopped and no Rust reference aliases this
                // owned page. A native replacement failure terminates before unsafe Drop.
                let result = unsafe {
                    memory.replace(
                        offset,
                        page,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_FIXED | libc::MAP_SHARED,
                        Some(file.as_fd()),
                        0,
                    )
                };
                match result {
                    Ok(()) => {}
                    Err(crate::runtime::memory::FixedError::BeforeUpdate(error)) => {
                        panic!("EOF mapping: {error}")
                    }
                    Err(crate::runtime::memory::FixedError::NativeUpdate(error)) => {
                        eprintln!("EOF mapping lost ownership at {offset:#x}: {error}");
                        std::process::abort();
                    }
                }
                Self::EndOfFile { offset, page, file }
            }
        }
    }

    pub fn arm(&self, memory: &mut Reservation) {
        match self {
            Self::Permission {
                offset,
                page,
                protection,
            } => memory.protect(*offset, *page, *protection).unwrap(),
            Self::EndOfFile { file, .. } => rustix::fs::ftruncate(file, 0).unwrap(),
        }
    }

    pub fn restore(&self, memory: &mut Reservation, expected: &mut [u8]) {
        match self {
            Self::Permission { offset, page, .. } => memory
                .protect(*offset, *page, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap(),
            Self::EndOfFile { offset, page, file } => {
                rustix::fs::ftruncate(file, *page as u64).unwrap();
                // Truncate discards the file payload independently of the guest attempt.
                expected[*offset..*offset + *page].fill(0);
            }
        }
    }

    /// 普通 store 的故障契约：受保护页上的字节不变；跨页时另一页上的字节可能已经
    /// 写入，只能是故障前或完整提交后的值。重做写入相同字节。
    pub fn check_plain_store(&self, before: &[u8], complete: &[u8], actual: &[u8], case: &str) {
        let (Self::Permission { offset, page, .. } | Self::EndOfFile { offset, page, .. }) = self;
        for (index, ((&old, &new), &got)) in before.iter().zip(complete).zip(actual).enumerate() {
            let guarded = (*offset..offset + page).contains(&index);
            assert!(
                got == old || !guarded && got == new,
                "{case}: byte {index:#x} before={old:#x} complete={new:#x} actual={got:#x}"
            );
        }
    }

    pub fn mappings(&self, memory: &Reservation) -> String {
        let start = memory.base();
        let end = start + memory.capacity() as u64;
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let lines: Vec<_> = maps
            .lines()
            .filter(|line| {
                let range = line.split_whitespace().next().unwrap();
                let (low, high) = range.split_once('-').unwrap();
                let low = u64::from_str_radix(low, 16).unwrap();
                let high = u64::from_str_radix(high, 16).unwrap();
                low < end && start < high
            })
            .collect();
        let file_size = match self {
            Self::EndOfFile { file, .. } => Some(rustix::fs::fstat(file).unwrap().st_size),
            Self::Permission { .. } => None,
        };
        format!(
            "window={start:#x}..{end:#x} backing_size={file_size:?}\n{}",
            lines.join("\n")
        )
    }

    pub fn write_fault_reference(&self, memory: &Reservation, slot: u64) -> Observation {
        let offset = match self {
            Self::Permission { offset, .. } | Self::EndOfFile { offset, .. } => *offset as u64,
        };
        let address = memory.base() + slot.max(offset);
        // SAFETY: This byte lies in the fixture's retained guarded mapping. Guest
        // execution is stopped and the serial test owns all access and oracle slots.
        unsafe { native::reference(Access::StoreByte, address as *mut u8, 0) }.unwrap()
    }

    pub fn check(
        &self,
        fault: &Fault,
        native: &Observation,
        slot: u64,
        width: usize,
        case: &str,
        maps: &str,
    ) {
        let signal = match self {
            Self::Permission { .. } => libc::SIGSEGV,
            Self::EndOfFile { .. } => libc::SIGBUS,
        };
        let details = format!(
            "case={case} guard={self:?} slot={slot:#x} signal={} code={} address={:#x} native_pc={:#x?} syndrome={:#x?}\n{maps}",
            fault.signal(),
            fault.code(),
            fault.address(),
            fault.native_pc,
            fault.syndrome
        );
        Self::capture(fault, native, &details);
        assert_eq!(fault.signal(), signal, "{details}");
        assert_eq!(
            (fault.signal(), fault.code()),
            (native.signal, native.code),
            "{details}; native={native:#x?}"
        );
        assert_eq!(
            native.pc, native.expected_pc,
            "{details}; native={native:#x?}"
        );
        assert!(
            fault.native_pc.is_some(),
            "probe must be a real hardware access: {details}"
        );
        assert!(
            (slot..slot + width as u64).contains(&fault.address()),
            "{details}"
        );
        assert_eq!(
            fault.syndrome.is_some(),
            native.syndrome.is_some(),
            "{details}"
        );
    }

    fn capture(fault: &Fault, native: &Observation, details: &str) {
        use std::io::Write;
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let path = std::path::Path::new(&directory).join("x64-page-faults.observations");
            let mut output = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .unwrap();
            writeln!(
                output,
                "{details}\nnative={native:#x?}\nshim_siginfo={:02x?}\n",
                fault.info().bytes()
            )
            .unwrap();
        }
    }
}
