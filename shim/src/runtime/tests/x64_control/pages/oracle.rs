//! 相同线程、VMA、地址和 signal disposition 下比较内核真实结果；不预设 si_code。
use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

#[derive(Clone, Copy, Debug)]
struct Case {
    name: &'static str,
    access: Access,
    page: FaultPage,
    high: bool,
    call: bool,
}

impl Case {
    fn record(self, details: &str, native: &native::Observation, fault: &Fault, mask: u64) {
        eprintln!(
            "x64 page oracle {}: native/shim signal={} code={} mask={mask:#x}",
            self.name, native.signal, native.code
        );
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let stem =
                std::path::Path::new(&directory).join(format!("x64-page-oracle-{}", self.name));
            std::fs::write(stem.with_extension("observation"), details).unwrap();
            std::fs::write(stem.with_extension("native-siginfo"), native.siginfo).unwrap();
            std::fs::write(stem.with_extension("shim-siginfo"), fault.info().bytes()).unwrap();
        }
    }
}

const CASES: [Case; 5] = [
    Case {
        name: "load-low-none",
        access: Access::Load,
        page: FaultPage::NoAccess,
        high: false,
        call: false,
    },
    Case {
        name: "load-high-none",
        access: Access::Load,
        page: FaultPage::NoAccess,
        high: true,
        call: false,
    },
    Case {
        name: "byte-store-readonly",
        access: Access::StoreByte,
        page: FaultPage::ReadOnly,
        high: false,
        call: true,
    },
    Case {
        name: "exclusive-readonly",
        access: Access::ExclusiveByte,
        page: FaultPage::ReadOnly,
        high: false,
        call: true,
    },
    Case {
        name: "load-eof",
        access: Access::Load,
        page: FaultPage::EndOfFile,
        high: false,
        call: false,
    },
];

#[test]
#[ignore = "Android diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_control::pages::oracle --ignored"]
fn actual_native_and_shim_faults_share_the_same_mapping_and_signal_entry() {
    let mut fixture = Fixture::new(65536);
    for case in CASES {
        compare(&mut fixture, case);
    }
}

fn compare(fixture: &mut Fixture, case: Case) {
    let boundary = fixture.memory.page_size() as u64 * 2;
    let slot = boundary - 1;
    let offset = if case.high {
        boundary
    } else {
        boundary - fixture.memory.page_size() as u64
    };
    let guard = Guard::new(&mut fixture.memory, offset as usize, case.page);
    fixture.write(slot, if case.call { 0 } else { 0x4321 });
    let mut state = fixture.state(PC, STACK);
    let bytes: &[u8] = if case.call {
        state.gpr[4] = slot + 8;
        &[0xe8, 0x10, 0, 0, 0]
    } else {
        state.gpr[0] = slot;
        &[0xff, 0x10]
    };
    let code = fixture.code(PC, bytes);
    let before = state.clone();
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let mask = thread_mask();
    let stop = fixture.execute(&code, &mut state);
    let address = (fixture.memory.base() + slot) as *mut u8;
    // SAFETY: The fixture retains all accessed bytes and owns any permitted write;
    // its guest call has stopped and this serial diagnostic is the only oracle.
    let native = unsafe { native::reference(case.access, address, 0) }.unwrap();
    let mut repeat = before.clone();
    let repeated = fixture.execute(&code, &mut repeat);
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("{case:?} shim={stop:?}")
    };
    let Stop::Fault(second) = repeated else {
        panic!("{case:?} shim repeat={repeated:?}")
    };
    let details = format!(
        "case={case:?}\n{maps}\nmask={mask:#x} after_mask={:#x}\nnative={native:#x?}\nshim={fault:#x?}\nrepeat={second:#x?}\n",
        thread_mask()
    );
    case.record(&details, &native, &fault, mask);
    assert_eq!(
        (native.signal, native.code, native.address),
        (
            fault.signal(),
            fault.code(),
            fixture.memory.base() + fault.address()
        ),
        "{details}"
    );
    assert_eq!(native.syndrome, fault.syndrome, "{details}");
    assert_eq!(native.pc, native.expected_pc, "{details}");
    assert_eq!((native.mask, thread_mask()), (mask, mask), "{details}");
    assert_eq!(
        (
            second.signal(),
            second.code(),
            second.address(),
            second.syndrome
        ),
        (
            fault.signal(),
            fault.code(),
            fault.address(),
            fault.syndrome
        ),
        "{details}"
    );
    assert_eq!(state, before, "{details}");
    assert_eq!(repeat, before, "{details}");
    assert_eq!(fixture.bytes(), memory, "{details}");
}

fn thread_mask() -> u64 {
    // SAFETY: sigset_t is integer storage; the query writes a complete live mask.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: A null input makes pthread_sigmask a query; set is writable.
    assert_eq!(
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut set) },
        0
    );
    (1..=64).fold(0, |mask, signal| {
        // SAFETY: set is initialized and signal is in the Linux signal-number range.
        mask | (u64::from(unsafe { libc::sigismember(&set, signal) } == 1) << (signal - 1))
    })
}
