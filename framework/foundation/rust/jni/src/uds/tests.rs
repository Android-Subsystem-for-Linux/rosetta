use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{MemfdFlags, memfd_create};

use super::{
    NativeUnixAddress, NativeUnixNamespace, NativeUnixServerSocket, NativeUnixSocket,
    UnixSocketError, adopt_test_fd,
};

fn unique_abstract(tag: &str) -> NativeUnixAddress {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    NativeUnixAddress {
        name: format!("asl.uds.test.{tag}.{}.{nanos}", std::process::id()),
        namespace: NativeUnixNamespace::Abstract,
    }
}

#[test]
fn abstract_connect_accept_io_options_and_scm_rights() {
    let addr = unique_abstract("full");
    let server = NativeUnixServerSocket::bind_and_listen(addr.clone(), 16, None, true)
        .expect("bind listener");
    let server_bg = Arc::clone(&server);
    let accept_thread = thread::spawn(move || server_bg.accept(2000, true, None));

    let client = NativeUnixSocket::new().expect("new client");
    client.set_so_linger(true, 2).expect("set linger");
    assert_eq!(client.get_so_linger().expect("get linger"), 2);
    client.connect(addr, 2000).expect("connect");

    let peer = accept_thread
        .join()
        .expect("accept join")
        .expect("accept peer");

    // Verify SO_PEERCRED matches our own PID/UID.
    let creds = peer.peer_credentials().expect("peer creds");
    assert_eq!(creds.pid as u32, std::process::id());
    assert_eq!(creds.uid, rustix::process::getuid().as_raw());

    // Verify TIOCOUTQ + FIONREAD + payload transfer.
    assert_eq!(client.pending_output_bytes().expect("tiocoutq empty"), 0);
    let payload: Vec<u8> = (0..512).map(|i| (i & 0xFF) as u8).collect();
    assert_eq!(client.write_from(&payload, 2000).expect("write"), 512);
    assert!(client.pending_output_bytes().expect("tiocoutq queued") >= 512);
    assert!(peer.available().expect("fionread") >= 512);

    let mut received = vec![0u8; 512];
    let mut offset = 0;
    while offset < received.len() {
        let n = peer.read_into(&mut received[offset..], 2000).expect("read");
        assert!(n > 0);
        offset += n as usize;
    }
    assert_eq!(received, payload);
    assert_eq!(client.pending_output_bytes().expect("tiocoutq drained"), 0);

    // Verify SCM_RIGHTS FD transfer (and auto-clear after first send).
    let mem = memfd_create(c"scm-test", MemfdFlags::CLOEXEC).expect("memfd");
    rustix::io::write(&mem, b"fd-magic").expect("write memfd");
    client
        .set_send_fds(vec![mem.as_raw_fd()])
        .expect("stage fd");
    assert_eq!(client.write_from(b"X", 2000).expect("send with fd"), 1);

    let mut marker = [0u8; 4];
    assert_eq!(peer.read_into(&mut marker, 2000).expect("recv with fd"), 1);
    assert_eq!(marker[0], b'X');
    let fds = peer.take_received_fds();
    assert_eq!(fds.len(), 1);
    let received_fd = adopt_test_fd(fds[0]);
    let mut check = [0u8; 8];
    let n = rustix::io::pread(&received_fd, &mut check, 0).expect("pread received fd");
    assert_eq!(&check[..n], b"fd-magic");
    // Second write must not re-send the previously staged FD.
    assert_eq!(client.write_from(b"Y", 2000).expect("send without fd"), 1);
    assert_eq!(peer.read_into(&mut marker, 2000).expect("recv second"), 1);
    assert!(peer.take_received_fds().is_empty());

    // Half-close output -> peer sees EOF (-1).
    client.shutdown_output().expect("shutdown wr");
    assert_eq!(peer.read_into(&mut marker, 2000).expect("eof"), -1);

    peer.close_socket();
    client.close_socket();
    server.shutdown();
}

#[test]
fn accept_timeout_and_close_unblocks_accept_and_read() {
    let addr = unique_abstract("lifecycle");
    let server =
        NativeUnixServerSocket::bind_and_listen(addr, 8, None, false).expect("bind listener");

    // 1. Accept timeout.
    assert!(matches!(
        server.accept(50, true, None),
        Err(UnixSocketError::Timeout { .. })
    ));

    // 2. Close unblocks concurrent accept.
    let server_bg = Arc::clone(&server);
    let waiter = thread::spawn(move || server_bg.accept(0, true, None));
    thread::sleep(Duration::from_millis(30));
    server.shutdown();
    assert!(matches!(
        waiter.join().expect("join"),
        Err(UnixSocketError::Closed)
    ));

    // 3. Close unblocks concurrent read on a connected socket.
    let addr2 = unique_abstract("read_close");
    let server2 = NativeUnixServerSocket::bind_and_listen(addr2.clone(), 8, None, false)
        .expect("bind listener 2");
    let s2 = Arc::clone(&server2);
    let t = thread::spawn(move || s2.accept(2000, true, None).expect("accept 2"));
    let client = NativeUnixSocket::new().expect("client 2");
    client.connect(addr2, 2000).expect("connect 2");
    let peer = t.join().expect("join 2");

    let peer_bg = Arc::clone(&peer);
    let reader = thread::spawn(move || {
        let mut buf = [0u8; 32];
        peer_bg.read_into(&mut buf, 0)
    });
    thread::sleep(Duration::from_millis(30));
    peer.close_socket();
    assert!(matches!(
        reader.join().expect("reader join"),
        Err(UnixSocketError::Closed)
    ));
    client.close_socket();
    server2.shutdown();
}

#[test]
fn filesystem_socket_roundtrip_and_read_timeout() {
    let dir = std::env::temp_dir().join(format!(
        "asl-uds-fs-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let sock_path = dir.join("test.sock");
    let addr = NativeUnixAddress {
        name: sock_path.to_string_lossy().into_owned(),
        namespace: NativeUnixNamespace::Filesystem,
    };

    let server =
        NativeUnixServerSocket::bind_and_listen(addr.clone(), 4, None, false).expect("bind fs");
    let s = Arc::clone(&server);
    let t = thread::spawn(move || s.accept(2000, true, None).expect("accept fs"));
    let client = NativeUnixSocket::new().expect("client fs");
    client.connect(addr, 2000).expect("connect fs");
    let peer = t.join().expect("join fs");

    let mut buf = [0u8; 16];
    assert!(matches!(
        peer.read_into(&mut buf, 50),
        Err(UnixSocketError::Timeout { .. })
    ));
    assert_eq!(client.write_from(b"ping", 1000).expect("write"), 4);
    let n = peer.read_into(&mut buf, 1000).expect("read");
    assert_eq!(&buf[..n as usize], b"ping");

    peer.close_socket();
    client.close_socket();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shutdown_input_does_not_abort_blocked_write_or_future_write() {
    let addr = unique_abstract("half_close_write");
    let server =
        NativeUnixServerSocket::bind_and_listen(addr.clone(), 4, None, false).expect("bind");
    let s = Arc::clone(&server);
    let accept_t = thread::spawn(move || s.accept(2000, true, None).expect("accept"));

    let client = NativeUnixSocket::new().expect("client");
    client.set_send_buffer_size(4096).expect("sndbuf");
    client.connect(addr, 2000).expect("connect");
    let peer = accept_t.join().expect("join accept");
    peer.set_receive_buffer_size(4096).expect("rcvbuf");

    // Shutdown read half before issuing a write large enough to hit EAGAIN and enter poll(OUT).
    client.shutdown_input().expect("shutdown_input");

    let payload = vec![0x3Cu8; 512 * 1024];
    let expected = payload.clone();
    let writer_client = Arc::clone(&client);
    let writer = thread::spawn(move || writer_client.write_from(&payload, 3000));

    thread::sleep(Duration::from_millis(30));
    let mut received = Vec::with_capacity(expected.len());
    let mut buf = [0u8; 16 * 1024];
    while received.len() < expected.len() {
        let n = peer.read_into(&mut buf, 3000).expect("peer read");
        assert!(n > 0);
        received.extend_from_slice(&buf[..n as usize]);
    }
    assert_eq!(
        writer.join().expect("writer join").expect("write succeeds"),
        expected.len() as u32
    );
    assert_eq!(received, expected);

    // Input shutdown still reports EOF immediately on reads.
    assert_eq!(client.read_into(&mut buf, 500).expect("read eof"), -1);

    peer.close_socket();
    client.close_socket();
    server.shutdown();
}

#[test]
fn fd_slot_close_reaps_fd_after_rwlock_poison() {
    let addr = unique_abstract("poison_reap");
    let server =
        NativeUnixServerSocket::bind_and_listen(addr.clone(), 4, None, false).expect("bind");
    let s = Arc::clone(&server);
    let accept_t = thread::spawn(move || s.accept(2000, true, None).expect("accept"));
    let client = NativeUnixSocket::new().expect("client");
    client.connect(addr, 2000).expect("connect");
    let peer = accept_t.join().expect("join accept");

    let slot =
        Arc::new(super::FdSlot::new(super::socket_unix_stream().expect("sock")).expect("slot"));
    let slot_bg = Arc::clone(&slot);
    let _ = thread::spawn(move || {
        let _guard = slot_bg.fd.write().unwrap();
        panic!("intentional poison");
    })
    .join();
    assert!(slot.fd.is_poisoned());
    assert!(slot.close());
    assert!(slot.fd.read().unwrap_or_else(|e| e.into_inner()).is_none());

    peer.close_socket();
    client.close_socket();
    server.shutdown();
}
