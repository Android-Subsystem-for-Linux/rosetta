use super::*;

#[test]
fn receiver_inputs_reject_non_fifo_write_blocking_and_non_cloexec_descriptors() {
    let name =
        "validation::receiver_inputs_reject_non_fifo_write_blocking_and_non_cloexec_descriptors";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    for kill in [false, true] {
        let non_fifo = rustix::fs::open(
            c"/dev/null",
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        invalid(non_fifo, kill);
        let pipe = Pipe::ordinary();
        invalid(pipe.write, kill);
        let pipe = Pipe::new(libc::O_CLOEXEC);
        invalid(pipe.read, kill);
        let pipe = Pipe::new(libc::O_NONBLOCK);
        invalid(pipe.read, kill);
    }
    println!("both receiver roles rejected four invalid descriptor shapes with EINVAL");
    Fixture::complete();
}

fn invalid(fd: OwnedFd, kill: bool) {
    let duplicate = rustix::io::fcntl_dupfd_cloexec(&fd, 0).unwrap();
    let raw = fd.as_raw_fd();
    let error = if kill {
        KillReceiver::bind(fd).err().unwrap()
    } else {
        ThreadReceiver::bind(fd).err().unwrap()
    };
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    // 同一线程没有在期间分配新的 FD；原 owned descriptor 必须已关闭。
    assert_eq!(unsafe { libc::fcntl(raw, libc::F_GETFD) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
    assert!(rustix::io::fcntl_getfd(&duplicate).is_ok());
}
