//! 原始 RMW 代码页的独立进程故障现场；不调用 DBT 或 recovery 求答案。
use super::*;

#[test]
fn capture_child() {
    let Ok(arguments) = std::env::var("SHIM_RMW_NATIVE_FAULT") else {
        return;
    };
    let fields: Vec<u64> = arguments
        .split(':')
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(fields.len(), 6);
    let case = Case {
        kind: OPERATIONS[fields[0] as usize],
        size: fields[1] as u32,
        acquire: true,
        release: true,
        source: if fields[3] != 0 { 0 } else { 1 },
        destination: 0,
        base: 2,
    };
    let mut window = FaultWindow::new(fields[2] as u32, c"shim-rmw-eof");
    // EOF must not remove the oracle's own text: its code is an independent mapping.
    let text = support::rw_reservation(window.page());
    // SAFETY: `text` owns an independent writable page sized to `window.page()`.
    let code = unsafe { Native::prepare(text.base(), window.page(), case) };
    let mut observed = super::super::native::Observation {
        result: fields[4],
        source: fields[5],
        address: window.base() + window.offset(),
        flags: 0xb000_0000,
    };
    support::capture_native_fault_child(
        "SHIM_RMW_NATIVE_FILE",
        window.base(),
        0x3f20_0c00,
        0x3820_0000,
        || {
            window.arm();
            // SAFETY: `code` is executable on `text` and `observed` points at the armed page.
            unsafe { Native::enter(&mut observed, code) };
            observed.result
        },
    );
}

pub(super) fn reference(index: usize, size: u32, kind: u32, case: Case, state: &Frame) -> Vec<u64> {
    support::run_native_fault_oracle(
        "runtime::tests::rmw::faults::native::capture_child",
        "SHIM_RMW_NATIVE_FAULT",
        &format!(
            "{index}:{size}:{kind}:{}:{}:{}",
            u8::from(case.source == case.destination),
            Case::read(state, case.destination),
            Case::read(state, case.source)
        ),
        "SHIM_RMW_NATIVE_FILE",
        &format!(
            "rmw-native-{}-{index}-{size}-{}-{}-{}",
            std::process::id(),
            case.source,
            case.destination,
            case.base
        ),
        None,
    )
}
