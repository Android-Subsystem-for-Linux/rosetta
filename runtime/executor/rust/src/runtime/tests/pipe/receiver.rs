use super::*;

#[test]
fn thread_owner_and_preexisting_data_are_observed_without_another_edge() {
    let name = "receiver::thread_owner_and_preexisting_data_are_observed_without_another_edge";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    thread::spawn(|| {
        let _mask = Mask::block();
        let pipe = Pipe::ordinary();
        Pipe::write(&pipe.write, &[1]); // 尚未 arm，不能靠之后的边沿才发现。
        let raw = pipe.read.as_raw_fd();
        let receiver = ThreadReceiver::bind(pipe.read).unwrap();
        let tid = rustix::thread::gettid().as_raw_pid();
        assert_ne!(tid, rustix::process::getpid().as_raw_pid());
        Pipe::owner(raw, uapi::F_OWNER_TID, tid, libc::SIGCHLD);
        assert_eq!(receiver.drain(), Drain::Read(1));
        assert_eq!(receiver.drain(), Drain::Empty);
        drop(pipe.write);
        assert_eq!(receiver.drain(), Drain::Closed);
        drop(receiver);
        println!("thread pipe owner={tid}; pre-arm data=1, then EAGAIN, then EOF");
    })
    .join()
    .unwrap();
    Fixture::complete();
}

#[test]
fn thread_preexisting_eof_is_not_an_empty_pipe() {
    let name = "receiver::thread_preexisting_eof_is_not_an_empty_pipe";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let _mask = Mask::block();
    let pipe = Pipe::ordinary();
    drop(pipe.write); // EOF 先于 F_SETFL(O_ASYNC)。
    let receiver = ThreadReceiver::bind(pipe.read).unwrap();
    assert_eq!(receiver.drain(), Drain::Closed);
    assert_eq!(receiver.drain(), Drain::Closed);
    drop(receiver);
    Fixture::complete();
}

#[test]
fn a_single_batch_is_limited_to_four_kib_with_more_data_available() {
    let name = "receiver::a_single_batch_is_limited_to_four_kib_with_more_data_available";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let _mask = Mask::block();
    let pipe = Pipe::ordinary();
    pipe.resize(8192);
    let capacity = pipe.capacity();
    let receiver = ThreadReceiver::bind(pipe.read).unwrap();
    Pipe::write(&pipe.write, &[0x5a; 8192]);
    assert_eq!(receiver.drain(), Drain::Read(4096));
    assert_eq!(receiver.drain(), Drain::Read(4096));
    assert_eq!(receiver.drain(), Drain::Empty);
    drop(pipe.write);
    assert_eq!(receiver.drain(), Drain::Closed);
    drop(receiver);
    println!("capacity={capacity}; same queued 8192 bytes required two batches");
    Fixture::complete();
}

#[test]
fn packet_pipe_drain_consumes_one_packet_without_claiming_to_empty_it() {
    let name = "receiver::packet_pipe_drain_consumes_one_packet_without_claiming_to_empty_it";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let _mask = Mask::block();
    let pipe = Pipe::new(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_DIRECT);
    // O_DIRECT 数据包模式每个数据包占 1 个宿主页槽位，连续写 2 包至少需要 2 个宿主页。
    pipe.resize((2 * rustix::param::page_size()) as i32);
    let receiver = ThreadReceiver::bind(pipe.read).unwrap();
    Pipe::write(&pipe.write, &[1]);
    Pipe::write(&pipe.write, &[2]);
    assert_eq!(receiver.drain(), Drain::Read(1));
    assert_eq!(receiver.drain(), Drain::Read(1));
    assert_eq!(receiver.drain(), Drain::Empty);
    drop(pipe.write);
    assert_eq!(receiver.drain(), Drain::Closed);
    drop(receiver);
    Fixture::complete();
}
