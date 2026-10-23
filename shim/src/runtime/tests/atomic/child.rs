//! 含真实 guest 等待循环的测试由独立进程拥有，超时必须杀回并回收。
use super::*;
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

impl Fixture {
    pub fn child(name: &str) -> bool {
        const MARKER: &str = "SHIM_CAS_LOOP_CHILD";
        if std::env::var(MARKER).as_deref() == Ok(name) {
            return false;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("runtime::tests::atomic::{name}"),
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(MARKER, name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "CAS loop deadline: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(2));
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
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        true
    }
}
