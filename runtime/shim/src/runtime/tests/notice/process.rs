use super::*;
use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Child as Process, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) struct Child {
    pub process: Process,
    pub writer: OwnedFd,
    metadata: File,
    pub tid: Option<i32>,
    deadline: Instant,
    pub trace: String,
    pub reaped_thread: bool,
    pub complete: bool,
}

impl Child {
    pub fn new(test: &str, case: &str) -> Self {
        let (reader, writer) = Self::pipe();
        let (metadata, output) = Self::pipe();
        let input = rustix::io::fcntl_dupfd_cloexec(&reader, 200).unwrap();
        let output = rustix::io::fcntl_dupfd_cloexec(&output, 200).unwrap();
        let (input_fd, output_fd) = (input.as_raw_fd(), output.as_raw_fd());
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                test,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CASE, case)
            .env(PARENT, std::process::id().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: The child closure only performs async-signal-safe dup2 on inherited FDs.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(input_fd, CONTROL) < 0 || libc::dup2(output_fd, METADATA) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        Self {
            process: command.spawn().unwrap(),
            writer,
            metadata: File::from(metadata),
            tid: None,
            deadline: Instant::now() + Duration::from_secs(30),
            trace: format!("test={test} case={case}\n"),
            reaped_thread: false,
            complete: false,
        }
    }

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        // SAFETY: fds has exactly the two writable slots required by pipe2.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        // SAFETY: Successful pipe2 transferred both distinct FDs to this owner.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    pub fn deadline(&self) {
        assert!(
            Instant::now() < self.deadline,
            "notice deadline: {}",
            self.trace
        );
    }

    pub fn metadata(&mut self) -> [u64; 4] {
        let mut line = Vec::new();
        loop {
            self.deadline();
            let mut byte = [0];
            match self.metadata.read(&mut byte) {
                Ok(0) => panic!("notice child ended before metadata"),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => line.push(byte[0]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_micros(50));
                }
                Err(error) => panic!("notice metadata: {error}"),
            }
        }
        let fields: Vec<u64> = std::str::from_utf8(&line)
            .unwrap()
            .split_whitespace()
            .map(|value| value.parse().unwrap())
            .collect();
        let fields: [u64; 4] = fields.try_into().unwrap();
        assert_eq!(fields[0], u64::from(self.process.id()));
        self.tid = Some(fields[1].try_into().unwrap());
        fields
    }

    pub fn stop_at_instruction(&mut self) -> (i32, u64, u64) {
        let [_, tid, target, message] = self.metadata();
        let tid = i32::try_from(tid).unwrap();
        assert_eq!(self.wait_stop(), libc::SIGSTOP);
        ptrace::request(
            api::PTRACE_SETOPTIONS,
            tid,
            0,
            api::PTRACE_O_EXITKILL as usize,
        )
        .unwrap();
        let original = ptrace::breakpoint_state(tid).unwrap();
        let mut armed = original;
        armed.dbg_regs[0].addr = target;
        // Linux arm64 encode_ctrl_reg: four byte lanes, execute, EL0, enabled.
        armed.dbg_regs[0].ctrl = (0xf << 5) | (2 << 1) | 1;
        ptrace::set_breakpoint_slot(tid, &armed).unwrap();
        ptrace::request(api::PTRACE_CONT, tid, 0, 0).unwrap();
        assert_eq!(self.wait_stop(), libc::SIGTRAP);
        let breakpoint = ptrace::signal_info(tid).unwrap();
        assert_eq!(
            breakpoint.si_code,
            linux_raw_sys::general::TRAP_HWBKPT as i32
        );
        let stopped = ptrace::registers(tid).unwrap();
        assert_eq!(stopped.pc, target);
        ptrace::set_breakpoint_slot(tid, &original).unwrap();
        let restored = ptrace::breakpoint_state(tid).unwrap();
        assert_eq!(restored.dbg_regs[0].addr, original.dbg_regs[0].addr);
        if original.dbg_regs[0].ctrl & 1 == 0 {
            // Linux retains a created perf event's len/type while disabling it.
            assert_eq!(restored.dbg_regs[0].ctrl & 1, 0);
        } else {
            assert_eq!(restored.dbg_regs[0].ctrl, original.dbg_regs[0].ctrl);
        }
        let unchanged = ptrace::registers(tid).unwrap();
        assert_eq!(
            (unchanged.regs, unchanged.sp, unchanged.pc, unchanged.pstate),
            (stopped.regs, stopped.sp, stopped.pc, stopped.pstate)
        );
        self.trace.push_str(&format!(
            "hardware-breakpoint target={target:#x} code={} info={:#x} original_ctrl={:#x} restored_ctrl={:#x}\n",
            breakpoint.si_code, original.dbg_info, original.dbg_regs[0].ctrl, restored.dbg_regs[0].ctrl
        ));
        (tid, target, message)
    }

    pub fn wait_for_peer(&mut self, stopped: i32, phase: u64, excluded: bool) {
        loop {
            let peer = ptrace::message(stopped, phase).unwrap();
            if peer == u32::MAX {
                assert!(
                    !excluded,
                    "ordinary writer completed while exclusive owner stayed stopped"
                );
                return;
            }
            if excluded && peer != 0 {
                let observation = std::fs::read_to_string(format!("/proc/{peer}/syscall")).unwrap();
                let fields: Vec<_> = observation.split_whitespace().collect();
                if fields.first().and_then(|field| field.parse::<i64>().ok())
                    == Some(libc::SYS_futex)
                {
                    let hex = |index: usize| {
                        u64::from_str_radix(fields[index].trim_start_matches("0x"), 16).unwrap()
                    };
                    let operation = hex(2);
                    assert_eq!(
                        operation,
                        (libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG) as u64
                    );
                    assert_ne!(hex(3), 0, "peer must wait for a published writer");
                    assert_eq!(u64::from(ptrace::message(stopped, hex(1)).unwrap()), hex(3));
                    self.trace
                        .push_str(&format!("peer={peer} wait={observation}"));
                    return;
                }
            }
            self.deadline();
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
    }

    pub fn capture(&self, module: &str, function: &str, case: &str) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let name = format!("{module}-{function}-{case}").replace("::", "-");
            std::fs::write(
                std::path::Path::new(&directory).join(format!("{name}.capture")),
                &self.trace,
            )
            .unwrap();
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        let _ = self.process.kill();
        if let Some(tid) = self.tid.filter(|_| !self.reaped_thread) {
            let _ = ptrace::request(api::PTRACE_CONT, tid, 0, libc::SIGKILL as usize);
            let mut status = 0;
            // SAFETY: tid is this object's ptraced child thread; status is writable.
            unsafe { libc::waitpid(tid, &mut status, libc::__WALL) };
        }
        let _ = self.process.wait();
        let mut stderr = String::new();
        if let Some(output) = self.process.stderr.as_mut() {
            let _ = output.read_to_string(&mut stderr);
        }
        eprint!("notice child failure: {stderr}");
    }
}
