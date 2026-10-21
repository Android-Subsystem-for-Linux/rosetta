mod transfer;

use super::*;
use std::{
    io::Read,
    os::unix::{net::UnixStream, process::ExitStatusExt},
    process::{Child, Command, Stdio},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Write,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Expected {
    Complete,
    Killed,
}

pub(super) struct Fixture {
    child: Option<Child>,
    control: UnixStream,
    writer: Option<OwnedFd>,
}

impl Fixture {
    pub fn child(name: &str, action: Action, expected: Expected) -> bool {
        const MARKER: &str = "SHIM_PIPE_CHILD";
        if std::env::var(MARKER).as_deref() == Ok(name) {
            return false;
        }
        let input = Pipe::ordinary();
        let (control, peer) = UnixStream::pair().unwrap();
        control
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                &format!("runtime::tests::pipe::{name}"),
                "--test-threads=1",
                "--nocapture",
            ])
            .env(MARKER, name)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Self::inherit(&mut command, input.read.as_raw_fd(), peer.as_raw_fd());
        let mut fixture = Self {
            child: Some(command.spawn().unwrap()),
            control,
            writer: Some(input.write),
        };
        drop(input.read);
        drop(peer);
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ready_error = None;
        if action != Action::None {
            let mut ready = [0u8];
            match fixture.control.read_exact(&mut ready) {
                Ok(()) if ready == [1] => {
                    match action {
                        Action::Write => Pipe::write(fixture.writer.as_ref().unwrap(), &[1]),
                        Action::Close => drop(fixture.writer.take()),
                        Action::None => unreachable!(),
                    }
                    // 正常 kill 可早于 ACK：NOSIGNAL 避免对子进程的关闭
                    // 反过来向测试父线程发送 SIGPIPE。
                    let ack =
                        rustix::net::send(&fixture.control, &[2], rustix::net::SendFlags::NOSIGNAL);
                    if let Err(error) = ack {
                        assert_eq!(expected, Expected::Killed);
                        assert_eq!(error, rustix::io::Errno::PIPE);
                    }
                }
                result => ready_error = Some(format!("ready={ready:?}: {result:?}")),
            }
        }
        let mut timed_out = false;
        loop {
            if fixture
                .child
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_some()
            {
                break;
            }
            if ready_error.is_some() || Instant::now() >= deadline {
                timed_out = true;
                let _ = fixture.child.as_mut().unwrap().kill();
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let output = fixture.child.take().unwrap().wait_with_output().unwrap();
        let details = format!(
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !timed_out,
            "pipe child deadline/handshake {ready_error:?}: {details}"
        );
        match expected {
            Expected::Complete => assert_eq!(output.status.code(), Some(73), "{details}"),
            Expected::Killed => {
                assert_eq!(output.status.signal(), Some(libc::SIGKILL), "{details}")
            }
        }
        print!("{}", String::from_utf8_lossy(&output.stdout));
        true
    }

    pub fn complete() -> ! {
        // 73 排除 --exact 拼错、零测试退出 0 的伪通过。
        unsafe { libc::_exit(73) }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
