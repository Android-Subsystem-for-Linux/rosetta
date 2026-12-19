use std::{
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::PermissionsExt,
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::{Notify, watch};
use zbus::{Connection, OwnedFd as ZbusOwnedFd, connection::AuthMechanism};

use crate::{
    AuthMode, ClientHandler, Errno, P2pDbusServer, Result, dbus_err_to_errno, errno_to_dbus,
    errno_with_msg, opt_fd_to_vec, resolve_indexed_fd, vec_to_opt_fd,
};

const TEST_PATH: &str = "/dev/asl/Test";
const TEST_IFACE: &str = "dev.asl.Test1";

struct TestIface;

#[zbus::interface(name = "dev.asl.Test1")]
impl TestIface {
    async fn echo_err(&self, code: i32) -> Result<i32> {
        if code == 0 {
            Ok(42)
        } else {
            Err(errno_to_dbus(Errno::new(code)))
        }
    }

    async fn dup_opt_fd(&self, fd_in: Vec<ZbusOwnedFd>) -> Result<Vec<ZbusOwnedFd>> {
        let maybe = vec_to_opt_fd(fd_in)?;
        Ok(opt_fd_to_vec(maybe))
    }
}

struct TestHandler {
    connected: AtomicUsize,
    disconnected: AtomicUsize,
    disconnect_notify: Notify,
}

impl TestHandler {
    fn new() -> Self {
        Self {
            connected: AtomicUsize::new(0),
            disconnected: AtomicUsize::new(0),
            disconnect_notify: Notify::new(),
        }
    }
}

impl ClientHandler for TestHandler {
    type Iface = TestIface;
    type Guard = usize;

    fn on_accept(&self, _stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        (TestIface, 1)
    }

    fn on_connected(&self, _guard: &mut Self::Guard, _conn: Connection) {
        self.connected.fetch_add(1, Ordering::SeqCst);
    }

    fn on_disconnected(&self, _guard: Self::Guard) {
        self.disconnected.fetch_add(1, Ordering::SeqCst);
        self.disconnect_notify.notify_waiters();
    }
}

fn temp_sock(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "asl-dbus-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("p2p.sock")
}

fn make_fd_pair() -> (OwnedFd, OwnedFd) {
    let (a, b) = std::os::unix::net::UnixStream::pair().expect("socketpair");
    (OwnedFd::from(a), OwnedFd::from(b))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_p2p_rpc_errno_opt_fd_and_disconnect() {
    let sock = temp_sock("external");
    let handler = Arc::new(TestHandler::new());
    let srv = P2pDbusServer::start(
        sock.clone(),
        AuthMode::External,
        TEST_PATH,
        &tokio::runtime::Handle::current(),
        Arc::clone(&handler),
    )
    .expect("start server");

    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let stream = std::os::unix::net::UnixStream::connect(&sock).expect("connect");
    let conn = zbus::connection::Builder::unix_stream(stream)
        .p2p()
        .auth_mechanism(AuthMechanism::External)
        .build()
        .await
        .expect("handshake");

    let val: i32 = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "EchoErr",
            &(0i32,),
        )
        .await
        .expect("ok call")
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(val, 42);
    assert_eq!(handler.connected.load(Ordering::SeqCst), 1);

    let err = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "EchoErr",
            &(Errno::ERFKILL.into_raw(),),
        )
        .await
        .unwrap_err();
    assert_eq!(dbus_err_to_errno(&err), Some(Errno::ERFKILL));
    assert!(err.to_string().contains("dev.asl.Error.ERFKILL"));

    // Unknown errno falls back to dev.asl.Error.E<N>.
    let err2 = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "EchoErr",
            &(250i32,),
        )
        .await
        .unwrap_err();
    assert_eq!(dbus_err_to_errno(&err2), Some(Errno::new(250)));

    // Optional FD: empty -> empty.
    let empty_fds: Vec<ZbusOwnedFd> = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "DupOptFd",
            &(Vec::<ZbusOwnedFd>::new(),),
        )
        .await
        .expect("empty opt fd")
        .body()
        .deserialize()
        .unwrap();
    assert!(empty_fds.is_empty());

    // Optional FD: 1 fd -> 1 fd.
    let (r, _w) = make_fd_pair();
    let got_fds: Vec<ZbusOwnedFd> = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "DupOptFd",
            &(opt_fd_to_vec(Some(r)),),
        )
        .await
        .expect("single opt fd")
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(got_fds.len(), 1);
    assert!(got_fds[0].as_raw_fd() >= 0);

    // Optional FD: >1 fds -> EINVAL.
    let (r1, w1) = make_fd_pair();
    let too_many = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "DupOptFd",
            &(vec![ZbusOwnedFd::from(r1), ZbusOwnedFd::from(w1)],),
        )
        .await
        .unwrap_err();
    assert_eq!(dbus_err_to_errno(&too_many), Some(Errno::EINVAL));

    drop(conn);
    tokio::time::timeout(Duration::from_secs(3), handler.disconnect_notify.notified())
        .await
        .expect("disconnect notified");
    assert_eq!(handler.disconnected.load(Ordering::SeqCst), 1);

    srv.shutdown().await;
    assert!(!sock.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn anonymous_p2p_on_current_thread_runtime() {
    let sock = temp_sock("anon");
    let handler = Arc::new(TestHandler::new());
    let srv = P2pDbusServer::start(
        sock.clone(),
        AuthMode::Anonymous,
        TEST_PATH,
        &tokio::runtime::Handle::current(),
        Arc::clone(&handler),
    )
    .expect("start anonymous server");

    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o666);

    let stream = std::os::unix::net::UnixStream::connect(&sock).expect("connect");
    let conn = zbus::connection::Builder::unix_stream(stream)
        .p2p()
        .auth_mechanism(AuthMechanism::Anonymous)
        .build()
        .await
        .expect("anon handshake");

    let val: i32 = conn
        .call_method(
            Some(TEST_IFACE),
            TEST_PATH,
            Some(TEST_IFACE),
            "EchoErr",
            &(0i32,),
        )
        .await
        .expect("anon call")
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(val, 42);

    // Server shutdown triggers on_disconnected even while client still holds connection.
    srv.shutdown().await;
    assert_eq!(handler.disconnected.load(Ordering::SeqCst), 1);
    drop(conn);
}

#[test]
fn indexed_fd_resolution() {
    let (r, w) = make_fd_pair();
    let mut fds = vec![Some(r), Some(w)];
    assert!(resolve_indexed_fd(&mut fds, -1).unwrap().is_none());
    assert!(resolve_indexed_fd(&mut fds, 0).unwrap().is_some());
    assert_eq!(
        resolve_indexed_fd(&mut fds, 0).unwrap_err().errno(),
        Errno::EINVAL
    );
    assert_eq!(
        resolve_indexed_fd(&mut fds, 2).unwrap_err().errno(),
        Errno::EINVAL
    );
    assert_eq!(
        errno_with_msg(Errno::new(-Errno::EBUSY.into_raw()), "busy").errno(),
        Errno::EBUSY
    );
}
