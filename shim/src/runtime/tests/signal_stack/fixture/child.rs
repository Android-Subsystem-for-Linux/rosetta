use super::*;
use std::process::{Command, Stdio};

impl Fixture {
    pub fn child(name: &str) -> bool {
        let marker = "SHIM_SIGNAL_STACK_CHILD";
        if std::env::var(marker).as_deref() == Ok(name) {
            return false;
        }
        let test = format!("runtime::tests::signal_stack::{name}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1", "--nocapture"])
            .env(marker, name)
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
                    "signal stack child deadline: {} {}",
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
        // Observation均写stderr；不转印提前_exit的child harness prologue。
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        true
    }

    pub fn complete() -> ! {
        // 非零成功码排除 --exact 拼错、没有真正执行危险子测试的伪通过。
        unsafe { libc::_exit(73) }
    }
}
