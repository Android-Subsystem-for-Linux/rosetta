use super::*;
use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

impl Fixture {
    fn source_fault_child() -> bool {
        let marker = "SHIM_SOURCE_FAULT_CHILD";
        if std::env::var_os(marker).is_some() {
            return false;
        }
        let test = concat!(
            "runtime::memory::address_space::tests::source::faults::",
            "truncated_backing_preserves_the_valid_prefix_and_reports_first_byte_fault"
        );
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env(marker, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "source fault child deadline: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(2));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(73),
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }
}

#[test]
fn truncated_backing_preserves_the_valid_prefix_and_reports_first_byte_fault() {
    if Fixture::source_fault_child() {
        return;
    }
    let file = Fixture::opened(2, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe { space.map(Fixture::arguments(0, 2 * PAGE, RX, SHARED, 0)) }.unwrap();
    assert_eq!(
        space.read_code(PAGE - 7, 14).unwrap(),
        [vec![1; 7], vec![2; 7]].concat()
    );
    rustix::fs::ftruncate(table.get(10).unwrap().file(), PAGE).unwrap();
    assert_eq!(space.read_code(PAGE - 7, 14).unwrap(), vec![1; 7]);
    assert_eq!(
        space.read_code(0, 2 * PAGE as usize).unwrap(),
        vec![1; PAGE as usize]
    );
    assert_eq!(
        space.read_code(PAGE, 1).unwrap_err().raw_os_error(),
        Some(libc::EFAULT)
    );
    // 首字节故障也来自真实宿主页：不修改 ledger，不把内核 EFAULT 伪造成 guest SIGBUS。
    let host_page = Fixture::host_page() as usize;
    let host_base = (space.guest_host_va(0) as usize) & !(host_page - 1);
    assert_eq!(
        unsafe { libc::mprotect(host_base as *mut _, host_page, libc::PROT_NONE) },
        0
    );
    assert_eq!(
        space.read_code(0, 1).unwrap_err().raw_os_error(),
        Some(libc::EFAULT)
    );
    assert_eq!(
        unsafe { libc::mprotect(host_base as *mut _, host_page, libc::PROT_READ) },
        0
    );
    assert_eq!(space.read_code(0, 1).unwrap(), vec![1]);
    drop(space);
    unsafe { libc::_exit(73) }
}
