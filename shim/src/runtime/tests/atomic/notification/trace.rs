use super::*;

pub(super) fn run(variant: u8) {
    let mut child = Child::new(variant);
    let [_, tid, target, message] = child.metadata();
    let tid = tid as i32;
    assert_eq!(child.wait_stop(), libc::SIGSTOP);
    ptrace::request(
        api::PTRACE_SETOPTIONS,
        tid,
        0,
        api::PTRACE_O_EXITKILL as usize,
    )
    .unwrap();
    for step in 0..100_000 {
        child.deadline();
        let registers = ptrace::registers(tid).unwrap();
        if registers.pc == target {
            break;
        }
        assert!(step < 99_999, "CAS post-commit PC was not reached");
        ptrace::request(api::PTRACE_SINGLESTEP, tid, 0, 0).unwrap();
        assert_eq!(child.wait_stop(), libc::SIGTRAP);
    }
    assert_eq!(ptrace::registers(tid).unwrap().pc, target);
    assert_eq!(ptrace::message(tid, message).unwrap(), NONE);
    let byte = [1u8];
    assert_eq!(
        unsafe { libc::write(child.writer.as_raw_fd(), byte.as_ptr().cast(), 1) },
        1
    );
    ptrace::request(api::PTRACE_CONT, tid, 0, 0).unwrap();
    assert_eq!(child.wait_stop(), libc::SIGCHLD);
    let delivered = ptrace::registers(tid).unwrap();
    let mut raw = Bytes([0u8; 128]);
    ptrace::request(api::PTRACE_GETSIGINFO, tid, 0, raw.as_mut_ptr() as usize).unwrap();
    let info = unsafe { &*raw.as_ptr().cast::<libc::siginfo_t>() };
    assert_eq!(
        delivered.pc, target,
        "real delivery must keep the selected post-CAS PC"
    );
    assert_eq!(
        (info.si_signo, info.si_code),
        (libc::SIGCHLD, libc::SI_SIGIO)
    );
    assert_eq!(ptrace::message(tid, message).unwrap(), NONE);
    child.trace.push_str(&format!(
        "target={target:#x} delivered={delivered:?} signal={} code={} msg=None\n",
        info.si_signo, info.si_code
    ));
    ptrace::request(api::PTRACE_CONT, tid, 0, libc::SIGCHLD as usize).unwrap();
    child.finish();
    child.capture(variant);
}
