use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::{
    NativeSharedReader, NativeSharedWriter, SharedReaderState, SharedWriterState, StreamError,
    open_shared_byte_stream_pair, send_shared_stream_finished,
};

fn open_pair(capacity: u32, slot_bytes: u32) -> (Arc<NativeSharedReader>, Arc<NativeSharedWriter>) {
    let fds = open_shared_byte_stream_pair(capacity, slot_bytes).expect("open pair");
    let reader = NativeSharedReader::open(
        fds.reader_memory_fd,
        fds.reader_control_fd,
        SharedReaderState {
            capacity: fds.capacity,
            slot_bytes: fds.slot_bytes,
            slot_offset: 0,
            slot_size: 0,
            consumed: 0,
            finished: false,
        },
    )
    .expect("open reader");
    let writer = NativeSharedWriter::open(
        fds.writer_memory_fd,
        fds.writer_control_fd,
        SharedWriterState {
            capacity: fds.capacity,
            slot_bytes: fds.slot_bytes,
            slot_offset: 0,
            pending: 0,
            finished: false,
        },
    )
    .expect("open writer");
    (reader, writer)
}

#[test]
fn ring_wrap_and_eof_roundtrip() {
    let (reader, writer) = open_pair(4096, 1024);
    let payload: Vec<u8> = (0..(1024 * 11 + 333))
        .map(|i| ((i * 37 + 13) & 0xFF) as u8)
        .collect();
    let expected = payload.clone();

    let producer = thread::spawn(move || {
        let written = writer.write_from(&payload).expect("write full payload");
        assert_eq!(written as usize, payload.len());
        writer.shutdown(true);
    });

    let mut received = Vec::with_capacity(expected.len());
    let mut chunk = [0u8; 311];
    loop {
        let n = reader.read_into(&mut chunk).expect("read chunk");
        if n < 0 {
            break;
        }
        received.extend_from_slice(&chunk[..n as usize]);
    }
    producer.join().expect("producer join");
    assert_eq!(received, expected);
    assert_eq!(reader.read_into(&mut chunk).expect("repeated EOF"), -1);
    reader.shutdown();
}

#[test]
fn single_threaded_write_close_then_read_succeeds() {
    let (reader, writer) = open_pair(4096, 1024);
    let payload = b"hello seqpacket single-thread";
    assert_eq!(
        writer.write_from(payload).expect("write"),
        payload.len() as u32
    );
    writer.shutdown(true);

    let mut out = [0u8; 64];
    let n = reader.read_into(&mut out).expect("read");
    assert_eq!(&out[..n as usize], payload);
    assert_eq!(reader.read_into(&mut out).expect("eof"), -1);
    reader.shutdown();
}

#[test]
fn terminal_error_propagates_after_queued_data() {
    let (reader, writer) = open_pair(4096, 1024);
    let payload = vec![0x5Au8; 1500];
    writer.write_from(&payload).expect("write");
    writer
        .finish(Some("producer exploded".into()))
        .expect("finish");
    writer.shutdown(false);

    let mut received = Vec::new();
    let mut buf = [0u8; 400];
    let err = loop {
        match reader.read_into(&mut buf) {
            Ok(n) if n >= 0 => received.extend_from_slice(&buf[..n as usize]),
            Ok(_) => panic!("expected Remote error, got EOF"),
            Err(e) => break e,
        }
    };
    assert_eq!(received, payload);
    assert!(matches!(err, StreamError::Remote { detail } if detail == "producer exploded"));
    reader.shutdown();
}

#[test]
fn mid_stream_parcel_handoff_resumes_both_reader_and_writer() {
    let (reader1, writer1) = open_pair(4096, 1024);
    let part1: Vec<u8> = (0..1500).map(|i| (i & 0xFF) as u8).collect();
    let part2: Vec<u8> = (0..3700).map(|i| ((i * 7 + 3) & 0xFF) as u8).collect();

    // Writer writes 1.5 slots (2 frames: 1024 + 476), then hands off via Parcel.
    assert_eq!(
        writer1.write_from(&part1).expect("write part1"),
        part1.len() as u32
    );
    let w_parcel = writer1.export_for_parcel(true).expect("export writer");
    assert!(matches!(writer1.write_from(b"x"), Err(StreamError::Closed)));

    // Reader reads only 300 bytes of the first 1024-byte slot, then hands off via Parcel.
    let mut head = [0u8; 300];
    assert_eq!(reader1.read_into(&mut head).expect("read head"), 300);
    assert_eq!(&head[..], &part1[..300]);
    let r_parcel = reader1.export_for_parcel(true).expect("export reader");
    assert!(matches!(
        reader1.read_into(&mut head),
        Err(StreamError::Closed)
    ));

    // Reconstruct both ends from state + FDs and stream the rest across multiple ring wraps.
    let writer2 = NativeSharedWriter::open(w_parcel.memory_fd, w_parcel.control_fd, w_parcel.state)
        .expect("reopen writer");
    let reader2 = NativeSharedReader::open(r_parcel.memory_fd, r_parcel.control_fd, r_parcel.state)
        .expect("reopen reader");

    let expected_tail = [&part1[300..], &part2[..]].concat();
    let producer = thread::spawn(move || {
        assert_eq!(
            writer2.write_from(&part2).expect("write part2"),
            part2.len() as u32
        );
        writer2.shutdown(true);
    });

    let mut tail = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        let n = reader2.read_into(&mut buf).expect("read tail");
        if n < 0 {
            break;
        }
        tail.extend_from_slice(&buf[..n as usize]);
    }
    producer.join().expect("producer join");
    assert_eq!(tail, expected_tail);
    reader2.shutdown();
}

#[test]
fn close_unblocks_blocked_reader_and_writer() {
    // 1. Reader blocked waiting for first frame.
    let (reader, writer) = open_pair(4096, 1024);
    let reader_bg = Arc::clone(&reader);
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 64];
        reader_bg.read_into(&mut buf)
    });
    thread::sleep(Duration::from_millis(30));
    reader.shutdown();
    assert!(matches!(
        handle.join().expect("join"),
        Err(StreamError::Closed)
    ));
    writer.shutdown(false);

    // 2. Writer blocked on full ring backpressure.
    let (reader2, writer2) = open_pair(2048, 1024);
    let writer_bg = Arc::clone(&writer2);
    let handle2 = thread::spawn(move || writer_bg.write_from(&[1u8; 3072]));
    thread::sleep(Duration::from_millis(30));
    writer2.shutdown(false);
    assert!(matches!(
        handle2.join().expect("join"),
        Err(StreamError::Closed)
    ));
    reader2.shutdown();
}

#[test]
fn send_finished_on_unmapped_control_fd_delivers_eof() {
    let fds = open_shared_byte_stream_pair(4096, 1024).expect("open pair");
    send_shared_stream_finished(fds.writer_control_fd, None).expect("send eof");
    // Drop writer raw FDs via temporary writer open/close(false) or raw close via OwnedFd.
    drop(super::adopt_raw_fd(fds.writer_memory_fd, "mem").expect("mem"));
    drop(super::adopt_raw_fd(fds.writer_control_fd, "ctrl").expect("ctrl"));

    let reader = NativeSharedReader::open(
        fds.reader_memory_fd,
        fds.reader_control_fd,
        SharedReaderState {
            capacity: fds.capacity,
            slot_bytes: fds.slot_bytes,
            slot_offset: 0,
            slot_size: 0,
            consumed: 0,
            finished: false,
        },
    )
    .expect("open reader");
    let mut buf = [0u8; 16];
    assert_eq!(reader.read_into(&mut buf).expect("eof"), -1);
    reader.shutdown();
}

#[test]
fn shutdown_and_send_finished_do_not_deadlock_when_reader_stalls() {
    use rustix::net::{SendFlags, send, sockopt};
    use std::os::fd::BorrowedFd;
    use std::sync::mpsc;

    #[allow(
        unsafe_code,
        reason = "Borrow live test socket FD to saturate SEQPACKET send buffer"
    )]
    fn fill_seqpacket_send_buffer(raw_fd: i32) {
        // SAFETY: `raw_fd` is a live socket owned by the active pair during this test.
        let fd = unsafe { BorrowedFd::borrow_raw(raw_fd) };
        let _ = sockopt::set_socket_send_buffer_size(fd, 4096);
        let filler = [0xABu8; 256];
        for _ in 0..4096 {
            match send(fd, &filler, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
                Ok(_) => {}
                Err(rustix::io::Errno::AGAIN) => return,
                Err(e) => panic!("unexpected send error while filling control socket: {e}"),
            }
        }
        panic!("control socket send buffer never saturated");
    }

    // 1. Mapped NativeSharedWriter::shutdown(true) must not block when reader never drains.
    let fds = open_shared_byte_stream_pair(4096, 1024).expect("open pair");
    let _reader_mem = super::adopt_raw_fd(fds.reader_memory_fd, "rmem").expect("rmem");
    let _reader_ctrl = super::adopt_raw_fd(fds.reader_control_fd, "rctrl").expect("rctrl");
    fill_seqpacket_send_buffer(fds.writer_control_fd);
    let writer = NativeSharedWriter::open(
        fds.writer_memory_fd,
        fds.writer_control_fd,
        SharedWriterState {
            capacity: fds.capacity,
            slot_bytes: fds.slot_bytes,
            slot_offset: 0,
            pending: 0,
            finished: false,
        },
    )
    .expect("open writer");
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        writer.shutdown(true);
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(2))
        .expect("writer.shutdown(true) deadlocked on stalled reader");
    handle.join().expect("join writer shutdown");

    // 2. Unmapped send_shared_stream_finished must fail with EAGAIN instead of blocking.
    let fds2 = open_shared_byte_stream_pair(4096, 1024).expect("open pair 2");
    let _rmem2 = super::adopt_raw_fd(fds2.reader_memory_fd, "rmem2").expect("rmem2");
    let _rctrl2 = super::adopt_raw_fd(fds2.reader_control_fd, "rctrl2").expect("rctrl2");
    let _wmem2 = super::adopt_raw_fd(fds2.writer_memory_fd, "wmem2").expect("wmem2");
    let wctrl2 = super::adopt_raw_fd(fds2.writer_control_fd, "wctrl2").expect("wctrl2");
    fill_seqpacket_send_buffer(fds2.writer_control_fd);
    let (tx2, rx2) = mpsc::channel();
    let raw_ctrl = fds2.writer_control_fd;
    let handle2 = thread::spawn(move || {
        let res = send_shared_stream_finished(raw_ctrl, Some("err".into()));
        let _ = tx2.send(res);
    });
    let res = rx2
        .recv_timeout(Duration::from_secs(2))
        .expect("send_shared_stream_finished deadlocked on stalled reader");
    assert!(matches!(res, Err(StreamError::Io { .. })));
    handle2.join().expect("join send_finished");
    drop(wctrl2);
}

#[test]
fn shutdown_reaps_active_stream_after_mutex_poison() {
    let (reader, writer) = open_pair(4096, 1024);
    let core_bg = Arc::clone(&writer);
    let _ = thread::spawn(move || {
        let _guard = core_bg.core.inner.lock().unwrap();
        panic!("intentional poison");
    })
    .join();
    assert!(writer.core.inner.is_poisoned());
    writer.shutdown(true);
    assert!(
        writer
            .core
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    );
    let mut buf = [0u8; 16];
    assert_eq!(
        reader
            .read_into(&mut buf)
            .expect("eof after poison shutdown"),
        -1
    );
    reader.shutdown();
}
