//! P2P D-Bus server implementing `dev.asl.Usb1` over `AF_UNIX` with `SCM_RIGHTS` FD passing.

use std::future::Future;
use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asl_dbus::{AuthMode, ClientHandler, Errno, P2pDbusServer, errno_with_msg};
use asl_dbus_contracts::usb::{
    USB_OBJECT_PATH, USB_SPEED_UNKNOWN, UsbDeviceWire, UsbInterface, UsbService,
};
use asl_foundation::sync::MutexUnpoisonExt;
use log::warn;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use zbus::{Connection, OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

use crate::protocol::{NativeUsbDeviceSnapshot, UsbHost};
use crate::state::{ActiveCounts, UsbEvent, UsbRegistry};

const BROADCAST_CAPACITY: usize = 256;

#[cfg(any(target_os = "linux", target_os = "android"))]
const USBDEVFS_GET_SPEED: usize = 0x0000_551f; // _IO('U', 31)

#[cfg(any(target_os = "linux", target_os = "android"))]
fn probe_fd_speed(fd: &OwnedFd) -> u8 {
    use std::os::fd::AsRawFd;
    // SAFETY: `USBDEVFS_GET_SPEED` is a read-only zero-argument ioctl on `fd` returning
    // `enum usb_device_speed` directly as the non-negative syscall return value.
    match unsafe {
        syscalls::syscall!(
            syscalls::Sysno::ioctl,
            fd.as_raw_fd(),
            USBDEVFS_GET_SPEED,
            0
        )
    } {
        Ok(val) if val <= usize::from(u8::MAX) => val as u8,
        _ => USB_SPEED_UNKNOWN,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn probe_fd_speed(_fd: &OwnedFd) -> u8 {
    USB_SPEED_UNKNOWN
}

pub(crate) struct ServerShared {
    registry: Mutex<UsbRegistry>,
    events_tx: broadcast::Sender<UsbEvent>,
    counts_tx: watch::Sender<ActiveCounts>,
    host: Mutex<Option<Arc<dyn UsbHost>>>,
    next_client_id: AtomicU64,
}

impl ServerShared {
    fn new(
        initial: Vec<NativeUsbDeviceSnapshot>,
        host: Arc<dyn UsbHost>,
    ) -> (Self, watch::Receiver<ActiveCounts>) {
        let mut registry = UsbRegistry::new();
        for snap in initial {
            let _ = registry.upsert_device(snap);
        }
        let (events_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (counts_tx, counts_rx) = watch::channel(ActiveCounts {
            connections: 0,
            leases: 0,
        });
        let shared = Self {
            registry: Mutex::new(registry),
            events_tx,
            counts_tx,
            host: Mutex::new(Some(host)),
            next_client_id: AtomicU64::new(1),
        };
        (shared, counts_rx)
    }

    fn host(&self) -> Option<Arc<dyn UsbHost>> {
        self.host.lock_unpoison().clone()
    }

    // Must be called while holding `self.registry` so `watch::Sender` preserves exact state order.
    fn publish_counts_locked(&self, counts: ActiveCounts) {
        self.counts_tx.send_replace(counts);
    }

    fn alloc_client_id(&self) -> u64 {
        self.next_client_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn on_device_attached(&self, snap: NativeUsbDeviceSnapshot) {
        let ev = self.registry.lock_unpoison().upsert_device(snap);
        if let Some(ev) = ev {
            let _ = self.events_tx.send(ev);
        }
    }

    pub fn on_device_detached(&self, device_id: u32) {
        let ev = self.registry.lock_unpoison().remove_device(device_id);
        if let Some(ev) = ev {
            let _ = self.events_tx.send(ev);
        }
    }

    fn drop_host(&self) {
        let _ = self.host.lock_unpoison().take();
    }
}

async fn run_counts_notifier(shared: Arc<ServerShared>, mut rx: watch::Receiver<ActiveCounts>) {
    while rx.changed().await.is_ok() {
        let counts = *rx.borrow_and_update();
        if let Some(host) = shared.host() {
            host.on_active_state_changed(counts.connections, counts.leases);
        }
    }
}

struct UsbClientService {
    shared: Arc<ServerShared>,
    client_id: u64,
    disconnected: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl UsbService for UsbClientService {
    async fn list_devices(&self) -> asl_dbus::Result<Vec<UsbDeviceWire>> {
        Ok(self.shared.registry.lock_unpoison().list_devices())
    }

    async fn open_device(
        &self,
        device_id: u32,
        request_permission: bool,
    ) -> asl_dbus::Result<(u64, UsbDeviceWire, ZbusOwnedFd)> {
        if self.disconnected.load(Ordering::Acquire) {
            return Err(errno_with_msg(Errno::ECONNRESET, "usb client disconnected"));
        }
        if self
            .shared
            .registry
            .lock_unpoison()
            .get_device(device_id)
            .is_none()
        {
            return Err(errno_with_msg(
                Errno::ENODEV,
                format!("usb device {device_id} not attached"),
            ));
        }
        let Some(host) = self.shared.host() else {
            return Err(errno_with_msg(Errno::ENODEV, "usb host shut down"));
        };
        let opened = host
            .open_device(device_id, request_permission)
            .await
            .map_err(|err| err.into_dbus_error())?;
        let Some(owned_fd) = opened.fd.take_fd() else {
            return Err(errno_with_msg(
                Errno::EIO,
                format!("usb host returned empty fd for device {device_id}"),
            ));
        };
        let speed = probe_fd_speed(&owned_fd);

        let (lease_id, wire, updated_ev) = {
            let mut reg = self.shared.registry.lock_unpoison();
            if self.disconnected.load(Ordering::Acquire) {
                return Err(errno_with_msg(
                    Errno::ECONNRESET,
                    format!("usb client disconnected while opening device {device_id}"),
                ));
            }
            let Some((wire, changed)) =
                reg.enrich_from_open(device_id, &opened.raw_descriptors, &opened.serial, speed)
            else {
                return Err(errno_with_msg(
                    Errno::ENODEV,
                    format!("usb device {device_id} detached during open"),
                ));
            };
            let (lease_id, counts) = reg.register_lease(self.client_id);
            self.shared.publish_counts_locked(counts);
            let ev = changed.then(|| UsbEvent::Updated(wire.clone()));
            (lease_id, wire, ev)
        };
        if let Some(ev) = updated_ev {
            let _ = self.shared.events_tx.send(ev);
        }
        Ok((lease_id, wire, ZbusOwnedFd::from(owned_fd)))
    }

    async fn close_device(&self, lease_id: u64) -> asl_dbus::Result<()> {
        let mut reg = self.shared.registry.lock_unpoison();
        let counts = reg.release_lease(self.client_id, lease_id);
        self.shared.publish_counts_locked(counts);
        Ok(())
    }
}

struct UsbClientGuard {
    client_id: u64,
    disconnected: Arc<AtomicBool>,
    events_rx: Option<broadcast::Receiver<UsbEvent>>,
    stop_rx: watch::Receiver<bool>,
    pump_task: Option<JoinHandle<()>>,
}

struct UsbClientHandler {
    shared: Arc<ServerShared>,
}

impl ClientHandler for UsbClientHandler {
    type Iface = UsbInterface;
    type Guard = UsbClientGuard;

    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let client_id = self.shared.alloc_client_id();
        let disconnected = Arc::new(AtomicBool::new(false));
        // Subscribe before handshake/ListDevices so no hotplug event is missed between
        // connecting and querying the initial device snapshot.
        let events_rx = self.shared.events_tx.subscribe();
        let svc = Arc::new(UsbClientService {
            shared: Arc::clone(&self.shared),
            client_id,
            disconnected: Arc::clone(&disconnected),
        });
        let guard = UsbClientGuard {
            client_id,
            disconnected,
            events_rx: Some(events_rx),
            stop_rx,
            pump_task: None,
        };
        (UsbInterface::new(svc), guard)
    }

    fn on_connected(&self, guard: &mut Self::Guard, conn: Connection) {
        {
            let mut reg = self.shared.registry.lock_unpoison();
            let counts = reg.on_client_connected(guard.client_id);
            self.shared.publish_counts_locked(counts);
        }

        let Some(events_rx) = guard.events_rx.take() else {
            return;
        };
        let stop_rx = guard.stop_rx.clone();
        guard.pump_task = Some(tokio::spawn(run_event_pump(conn, events_rx, stop_rx)));
    }

    fn on_disconnected_async(
        &self,
        mut guard: Self::Guard,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if let Some(pump) = guard.pump_task.take() {
                pump.abort();
                let _ = pump.await;
            }
            let mut reg = self.shared.registry.lock_unpoison();
            guard.disconnected.store(true, Ordering::Release);
            let counts = reg.on_client_disconnected(guard.client_id);
            self.shared.publish_counts_locked(counts);
        })
    }
}

async fn run_event_pump(
    conn: Connection,
    mut rx: broadcast::Receiver<UsbEvent>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let Ok(emitter) = SignalEmitter::new(&conn, USB_OBJECT_PATH) else {
        return;
    };
    loop {
        let next = tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            () = conn.closed() => break,
            ev = rx.recv() => ev,
        };
        let event = match next {
            Ok(ev) => ev,
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                // Close connection so Sentry reconnects and reconciles via ListDevices().
                warn!("usb hotplug event stream lagged by {skipped}; closing peer for resync");
                let _ = conn.close().await;
                break;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        };
        let res = match event {
            UsbEvent::Added(dev) => UsbInterface::device_added(&emitter, dev).await,
            UsbEvent::Updated(dev) => UsbInterface::device_updated(&emitter, dev).await,
            UsbEvent::Removed(id) => UsbInterface::device_removed(&emitter, id).await,
        };
        if let Err(err) = res {
            warn!("usb hotplug signal emit failed: {err}");
            break;
        }
    }
}

/// Top-level USB P2P D-Bus server owning its shared registry and optional Tokio runtime.
pub struct UsbServer {
    shared: Arc<ServerShared>,
    dbus: P2pDbusServer,
    notifier_task: Mutex<Option<JoinHandle<()>>>,
    runtime: Option<Runtime>,
}

impl UsbServer {
    /// Starts a standalone [`UsbServer`] backed by its own multi-thread Tokio runtime.
    pub fn start(
        socket_path: PathBuf,
        initial: Vec<NativeUsbDeviceSnapshot>,
        host: Arc<dyn UsbHost>,
    ) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("asl-usb-rt")
            .enable_all()
            .build()?;
        let mut server = Self::start_on(socket_path, initial, host, runtime.handle())?;
        server.runtime = Some(runtime);
        Ok(server)
    }

    /// Starts a [`UsbServer`] on an existing Tokio runtime handle.
    pub fn start_on(
        socket_path: PathBuf,
        initial: Vec<NativeUsbDeviceSnapshot>,
        host: Arc<dyn UsbHost>,
        handle: &Handle,
    ) -> io::Result<Self> {
        let (shared_val, counts_rx) = ServerShared::new(initial, host);
        let shared = Arc::new(shared_val);
        let handler = Arc::new(UsbClientHandler {
            shared: Arc::clone(&shared),
        });
        let dbus = P2pDbusServer::start(
            socket_path,
            AuthMode::External,
            USB_OBJECT_PATH,
            handle,
            handler,
        )?;
        let notifier = handle.spawn(run_counts_notifier(Arc::clone(&shared), counts_rx));
        Ok(Self {
            shared,
            dbus,
            notifier_task: Mutex::new(Some(notifier)),
            runtime: None,
        })
    }

    pub fn on_device_attached(&self, snap: NativeUsbDeviceSnapshot) {
        self.shared.on_device_attached(snap);
    }

    pub fn on_device_detached(&self, device_id: u32) {
        self.shared.on_device_detached(device_id);
    }

    pub fn active_counts(&self) -> ActiveCounts {
        self.shared.registry.lock_unpoison().active_counts()
    }

    pub fn list_devices(&self) -> Vec<UsbDeviceWire> {
        self.shared.registry.lock_unpoison().list_devices()
    }

    pub async fn shutdown(&self) {
        self.dbus.shutdown().await;
        let task = self.notifier_task.lock_unpoison().take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        self.shared.drop_host();
    }
}

impl Drop for UsbServer {
    fn drop(&mut self) {
        if let Some(task) = self.notifier_task.lock_unpoison().take() {
            task.abort();
        }
        if let Some(runtime) = self.runtime.take() {
            // Avoid Tokio panic if a standalone UsbServer is ever dropped inside an async worker.
            if Handle::try_current().is_ok() {
                runtime.shutdown_background();
            } else {
                drop(runtime);
            }
        }
    }
}
