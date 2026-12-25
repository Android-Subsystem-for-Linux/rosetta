//! Single-source P2P D-Bus interface definitions shared by host services,
//! Rust clients (auto-generated `#[zbus::interface(proxy(...))]`), and Go clients
//! (auto-generated via `zbus` introspection XML -> `dbus-codegen-go`).

pub mod agent;
pub mod bluetooth;
pub mod camera;
pub mod codec;
pub mod errno;
pub mod inference;
pub mod shm;
pub mod tpm;
pub mod usb;

pub use errno::{
    ERROR_PREFIX, Errno, ErrnoError, Result, dbus_err_to_errno, errno_to_dbus, errno_with_msg,
    io_err_to_dbus, opt_fd_to_vec, vec_to_opt_fd,
};

use zbus::object_server::Interface;

macro_rules! define_service_interface {
    (
        $(#[$meta:meta])*
        $iface:ident => $service:ident
    ) => {
        $(#[$meta])*
        pub struct $iface(Option<std::sync::Arc<dyn $service>>);

        impl $iface {
            pub fn new(service: std::sync::Arc<dyn $service>) -> Self {
                Self(Some(service))
            }

            pub(crate) fn introspect_stub() -> Self {
                Self(None)
            }

            fn svc(&self) -> &dyn $service {
                self.0.as_deref().expect(concat!(
                    stringify!($iface),
                    " introspect stub invoked at runtime"
                ))
            }
        }
    };
}
pub(crate) use define_service_interface;

/// Formats one or more `zbus` interfaces into a standard freedesktop `<node>` XML document.
pub fn render_introspection_node(interfaces: &[&dyn Interface]) -> String {
    let mut xml = String::from(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n",
    );
    for iface in interfaces {
        iface.introspect_to_writer(&mut xml, 2);
    }
    xml.push_str("</node>\n");
    xml
}

/// Resolves canonical interface names into their introspection `<node>` XML document.
pub fn introspect_by_names(names: &[String]) -> std::result::Result<String, String> {
    let ag = agent::GraphicsAgentInterface::introspect_stub();
    let bt = bluetooth::BluetoothInterface::introspect_stub();
    let cam = camera::CameraInterface::introspect_stub();
    let cod = codec::CodecInterface::introspect_stub();
    let inf = inference::InferenceInterface::introspect_stub();
    let shm = shm::ShmInterface::introspect_stub();
    let shm_sink = shm::ShmSinkInterface::introspect_stub();
    let tpm = tpm::TpmInterface::introspect_stub();
    let usb = usb::UsbInterface::introspect_stub();
    let mut selected: Vec<&dyn Interface> = Vec::with_capacity(names.len());
    for name in names {
        match name.as_str() {
            "agent" => selected.push(&ag),
            "bluetooth" => selected.push(&bt),
            "camera" => selected.push(&cam),
            "codec" => selected.push(&cod),
            "inference" => selected.push(&inf),
            "shm" => selected.push(&shm),
            "shm_sink" => selected.push(&shm_sink),
            "tpm" => selected.push(&tpm),
            "usb" => selected.push(&usb),
            other => return Err(format!("unknown D-Bus contract interface: {other}")),
        }
    }
    Ok(render_introspection_node(&selected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn introspect_all_contracts_emit_valid_node_xml() {
        let names: Vec<String> = [
            "agent",
            "bluetooth",
            "camera",
            "codec",
            "inference",
            "shm",
            "shm_sink",
            "tpm",
            "usb",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let xml = introspect_by_names(&names).expect("introspect all contracts");
        for iface in [
            "dev.asl.GraphicsAgent1",
            "dev.asl.Bluetooth1",
            "dev.asl.Camera1",
            "dev.asl.Codec1",
            "dev.asl.Inference1",
            "dev.asl.Shm1",
            "dev.asl.ShmSink1",
            "dev.asl.Tpm1",
            "dev.asl.Usb1",
        ] {
            assert!(
                xml.contains(&format!("interface name=\"{iface}\"")),
                "missing interface {iface} in XML:\n{xml}"
            );
        }
        assert!(xml.contains("method name=\"Attach\""));
        assert!(xml.contains("method name=\"Lookup\""));
        assert!(xml.contains("method name=\"Deliver\""));
        assert!(xml.contains("method name=\"GetConnList\""));
        assert!(xml.contains("a(ayyy)"));
        assert!(xml.contains("signal name=\"Incoming\""));
        assert!(xml.contains("signal name=\"FrameReady\""));
        assert!(xml.contains("signal name=\"OutputReady\""));
        assert!(xml.contains("method name=\"OpenDevice\""));
        assert!(xml.contains("signal name=\"DeviceAdded\""));
        assert!(xml.contains("(uyyyqqqqyyyyyyybsssaya(yyyyyyys))"));

        let err = introspect_by_names(&["unknown".to_owned()]).expect_err("unknown interface");
        assert!(err.contains("unknown"));
    }
}
