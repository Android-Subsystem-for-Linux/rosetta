//! Canonical `dev.asl.Inference1` P2P D-Bus handshake contract between Sentry and host
//! `InferenceService`. Once Sentry exports `dev.asl.Shm1` on the connection, it invokes `Attach()`
//! so `InferenceService` records the active peer connection for subsequent shm lookups.

pub const INFERENCE_OBJECT_PATH: &str = "/dev/asl/Inference";
pub const INFERENCE_INTERFACE_NAME: &str = "dev.asl.Inference1";

#[async_trait::async_trait]
pub trait InferenceService: Send + Sync + 'static {
    async fn attach(&self, conn: zbus::Connection) -> crate::Result<()>;
}

crate::define_service_interface!(
    /// Thin `zbus` interface adapter delegating to [`InferenceService`].
    /// Also generates [`InferenceProxy`] and exports introspection XML for `dbus-codegen-go`.
    InferenceInterface => InferenceService
);

#[zbus::interface(
    name = "dev.asl.Inference1",
    proxy(
        default_service = "dev.asl.Inference1",
        default_path = "/dev/asl/Inference",
        async_name = "InferenceProxy",
    )
)]
impl InferenceInterface {
    async fn attach(&self, #[zbus(connection)] conn: &zbus::Connection) -> crate::Result<()> {
        self.svc().attach(conn.clone()).await
    }
}
