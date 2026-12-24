//! 独立进程捕获原生 CAS 的真实同步异常；不安装测试版 runtime handler。
use super::*;

#[test]
fn capture_child() {
    let Ok(arguments) = std::env::var("SHIM_CAS_FAULT") else {
        return;
    };
    let fields: Vec<u64> = arguments
        .split(':')
        .map(|part| part.parse().unwrap())
        .collect();
    assert_eq!(fields.len(), 3);
    let mut window = FaultWindow::new(fields[0] as u32, c"shim-cas-eof");
    let case = Case {
        size: fields[1] as u32,
        acquire: true,
        release: true,
        expected: 0,
        desired: 1,
        base: 2,
    };
    support::capture_native_fault_child(
        "SHIM_CAS_FAULT_FILE",
        window.base(),
        0x3fa0_7c00,
        0x08a0_7c00,
        || {
            window.arm();
            Native::compare(case, fields[2], DESIRED, window.base() + window.offset())
        },
    );
}

pub(super) fn reference(kind: u32, size: u32, expected: u64) -> Vec<u64> {
    support::run_native_fault_oracle(
        "runtime::tests::atomic::faults::native::capture_child",
        "SHIM_CAS_FAULT",
        &format!("{kind}:{size}:{expected}"),
        "SHIM_CAS_FAULT_FILE",
        &format!("cas-fault-{}-{kind}-{size}-{expected}", std::process::id()),
        Some(&format!(
            "cas-native-fault-{kind}-{size}-{expected}.capture"
        )),
    )
}
