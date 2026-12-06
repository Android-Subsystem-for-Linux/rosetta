use super::*;

#[test]
fn process_owner_remains_after_the_binding_native_thread_exits() {
    let name = "kill::process_owner_remains_after_the_binding_native_thread_exits";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let fd = Fixture::input();
    let raw = fd.as_raw_fd();
    let receiver = thread::spawn(move || KillReceiver::bind(fd).unwrap())
        .join()
        .unwrap();
    Pipe::owner(
        raw,
        uapi::F_OWNER_PID,
        rustix::process::getpid().as_raw_pid(),
        libc::SIGKILL,
    );
    // receiver 一直留到本进程真正退出，父 writer 也在 wait 完成前存活。
    std::hint::black_box(&receiver);
    Fixture::complete();
}

#[test]
fn process_bind_with_preexisting_data_is_actually_sigkill() {
    run(
        "kill::process_bind_with_preexisting_data_is_actually_sigkill",
        Action::Write,
        true,
    );
}

#[test]
fn process_bind_with_preexisting_eof_is_actually_sigkill() {
    run(
        "kill::process_bind_with_preexisting_eof_is_actually_sigkill",
        Action::Close,
        true,
    );
}

#[test]
fn process_write_after_binding_kills_even_after_the_binding_thread_exits() {
    run(
        "kill::process_write_after_binding_kills_even_after_the_binding_thread_exits",
        Action::Write,
        false,
    );
}

#[test]
fn process_writer_close_after_binding_is_actually_sigkill() {
    run(
        "kill::process_writer_close_after_binding_is_actually_sigkill",
        Action::Close,
        false,
    );
}

fn run(name: &str, action: Action, before_bind: bool) {
    if Fixture::child(name, action, Expected::Killed) {
        return;
    }
    let fd = Fixture::input();
    let raw = fd.as_raw_fd();
    if before_bind {
        // 父先收到 READY，再写/关，ACK 后才开始 bind，强制覆盖早窗口。
        Fixture::ready();
    }
    let receiver = thread::spawn(move || KillReceiver::bind(fd).unwrap())
        .join()
        .unwrap();
    assert!(
        !before_bind,
        "pending kill incorrectly returned a usable receiver"
    );
    Pipe::owner(
        raw,
        uapi::F_OWNER_PID,
        rustix::process::getpid().as_raw_pid(),
        libc::SIGKILL,
    );
    std::hint::black_box(&receiver);
    Fixture::ready();
    Fixture::await_kill();
}
