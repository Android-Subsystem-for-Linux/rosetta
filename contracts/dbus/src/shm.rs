//! Canonical generic P2P D-Bus contracts (`dev.asl.Shm1` + `dev.asl.ShmSink1`) for exporting
//! container `/dev/shm/<key>` files as host `memfd` descriptors across Sentry and host Employees.
//!
//! `Lookup` triggers an outbound synchronous `ShmSink1.Deliver(req_id, fd)` from Sentry back
//! to the host consumer before `Lookup` returns, avoiding `godbus` `Export` reply `UnixFD`
//! lifetime and leak issues while preserving synchronous `dev.asl.Error.*` status propagation.

use std::os::fd::OwnedFd;

use zbus::OwnedFd as ZbusOwnedFd;

pub const SHM_OBJECT_PATH: &str = "/dev/asl/Shm";
pub const SHM_INTERFACE_NAME: &str = "dev.asl.Shm1";

pub const SHM_SINK_OBJECT_PATH: &str = "/dev/asl/ShmSink";
pub const SHM_SINK_INTERFACE_NAME: &str = "dev.asl.ShmSink1";

#[async_trait::async_trait]
pub trait ShmService: Send + Sync + 'static {
    async fn lookup(&self, req_id: u64, key: String) -> crate::Result<()>;
}

crate::define_service_interface!(
    /// Thin `zbus` interface adapter delegating to [`ShmService`].
    /// Also generates [`ShmProxy`] and exports introspection XML for `dbus-codegen-go`.
    ShmInterface => ShmService
);

#[zbus::interface(
    name = "dev.asl.Shm1",
    proxy(
        default_service = "dev.asl.Shm1",
        default_path = "/dev/asl/Shm",
        async_name = "ShmProxy",
    )
)]
impl ShmInterface {
    async fn lookup(&self, req_id: u64, key: String) -> crate::Result<()> {
        self.svc().lookup(req_id, key).await
    }
}

#[async_trait::async_trait]
pub trait ShmSinkService: Send + Sync + 'static {
    async fn deliver(&self, req_id: u64, fd: OwnedFd) -> crate::Result<()>;
}

crate::define_service_interface!(
    /// Thin `zbus` interface adapter delegating to [`ShmSinkService`].
    /// Also generates [`ShmSinkProxy`] and exports introspection XML for `dbus-codegen-go`.
    ShmSinkInterface => ShmSinkService
);

#[zbus::interface(
    name = "dev.asl.ShmSink1",
    proxy(
        default_service = "dev.asl.ShmSink1",
        default_path = "/dev/asl/ShmSink",
        async_name = "ShmSinkProxy",
    )
)]
impl ShmSinkInterface {
    async fn deliver(&self, req_id: u64, fd: ZbusOwnedFd) -> crate::Result<()> {
        self.svc().deliver(req_id, fd.into()).await
    }
}
