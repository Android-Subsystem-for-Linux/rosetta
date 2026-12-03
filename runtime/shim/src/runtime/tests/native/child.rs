//! 原生链接错误可能形成真实循环，独立设备子进程保留有界失败与完整输出。
use super::*;
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

impl Fixture {
    pub fn child(name: &str) -> bool {
        const MARKER: &str = "SHIM_NATIVE_CHILD";
        if std::env::var(MARKER).as_deref() == Ok(name) {
            return false;
        }
        let test = format!("runtime::tests::native::{name}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1", "--nocapture"])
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
                    "native chain deadline: {} {}",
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

    pub fn complete() -> ! {
        unsafe { libc::_exit(73) }
    }
}
