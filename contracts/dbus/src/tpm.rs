//! Canonical `dev.asl.Tpm1` P2P D-Bus contract between Sentry `/dev/tpm*` and host `TpmTrade`.

use std::sync::Arc;

pub const TPM_OBJECT_PATH: &str = "/dev/asl/Tpm";
pub const TPM_INTERFACE_NAME: &str = "dev.asl.Tpm1";

/// TCG TPM 2.0 command/response fixed header length (`tag: u16 + size: u32 + cc/rc: u32`).
pub const TPM_FRAME_HEADER_SIZE: usize = 10;

/// Maximum TPM 2.0 command/response frame size aligned with `libtpms` `TPM_BUFFER_MAX`.
pub const TPM_MAX_PAYLOAD_SIZE: usize = 4096;

#[async_trait::async_trait]
pub trait TpmService: Send + Sync + 'static {
    async fn transmit(&self, cmd: Vec<u8>) -> asl_dbus::Result<Vec<u8>>;
    async fn cancel(&self) -> asl_dbus::Result<()>;
    async fn snapshot(&self) -> asl_dbus::Result<Vec<u8>>;
    async fn restore(&self, blob: Vec<u8>) -> asl_dbus::Result<()>;
}

/// Thin `zbus` interface adapter delegating to [`TpmService`].
/// Also generates [`TpmProxy`] and exports introspection XML for `dbus-codegen-go`.
pub struct TpmInterface(Option<Arc<dyn TpmService>>);

impl TpmInterface {
    pub fn new(service: Arc<dyn TpmService>) -> Self {
        Self(Some(service))
    }

    pub(crate) fn introspect_stub() -> Self {
        Self(None)
    }

    fn svc(&self) -> &dyn TpmService {
        self.0
            .as_deref()
            .expect("TpmInterface introspect stub invoked at runtime")
    }
}

#[zbus::interface(
    name = "dev.asl.Tpm1",
    proxy(
        default_service = "dev.asl.Tpm1",
        default_path = "/dev/asl/Tpm",
        async_name = "TpmProxy",
    )
)]
impl TpmInterface {
    #[zbus(out_args("response"))]
    async fn transmit(&self, cmd: Vec<u8>) -> asl_dbus::Result<Vec<u8>> {
        self.svc().transmit(cmd).await
    }

    async fn cancel(&self) -> asl_dbus::Result<()> {
        self.svc().cancel().await
    }

    #[zbus(out_args("blob"))]
    async fn snapshot(&self) -> asl_dbus::Result<Vec<u8>> {
        self.svc().snapshot().await
    }

    async fn restore(&self, blob: Vec<u8>) -> asl_dbus::Result<()> {
        self.svc().restore(blob).await
    }
}
