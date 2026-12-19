//! Single-source P2P D-Bus interface definitions shared by host services,
//! Rust clients (auto-generated `#[zbus::interface(proxy(...))]`), and Go clients
//! (auto-generated via `zbus` introspection XML -> `dbus-codegen-go`).

pub mod agent;
pub mod bluetooth;
pub mod camera;
pub mod codec;
pub mod tpm;

use zbus::object_server::Interface;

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
pub fn introspect_by_names(names: &[String]) -> Result<String, String> {
    let ag = agent::DisplayAgentInterface::introspect_stub();
    let bt = bluetooth::BluetoothInterface::introspect_stub();
    let cam = camera::CameraInterface::introspect_stub();
    let cod = codec::CodecInterface::introspect_stub();
    let tpm = tpm::TpmInterface::introspect_stub();
    let mut selected: Vec<&dyn Interface> = Vec::with_capacity(names.len());
    for name in names {
        match name.as_str() {
            "agent" => selected.push(&ag),
            "bluetooth" => selected.push(&bt),
            "camera" => selected.push(&cam),
            "codec" => selected.push(&cod),
            "tpm" => selected.push(&tpm),
            other => return Err(format!("unknown D-Bus contract interface: {other}")),
        }
    }
    Ok(render_introspection_node(&selected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn introspect_bluetooth_emits_valid_node_xml() {
        let xml = introspect_by_names(&["bluetooth".to_owned()]).expect("introspect bluetooth");
        assert!(xml.contains("interface name=\"dev.asl.Bluetooth1\""));
        assert!(xml.contains("method name=\"GetConnList\""));
        assert!(xml.contains("a(ayyy)"));
        assert!(xml.contains("signal name=\"Incoming\""));
    }
}
