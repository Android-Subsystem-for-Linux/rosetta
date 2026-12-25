//! USB 2.0/3.0 binary descriptor synthesis and raw hardware descriptor parsing.

use std::collections::BTreeMap;

use asl_dbus_contracts::usb::{
    USB_SPEED_FULL, USB_SPEED_HIGH, USB_SPEED_SUPER, USB_SPEED_SUPER_PLUS, USB_SPEED_UNKNOWN,
    UsbInterfaceWire,
};

use crate::protocol::{NativeUsbConfig, NativeUsbDeviceSnapshot};

const USB_DT_DEVICE: u8 = 0x01;
const USB_DT_CONFIG: u8 = 0x02;
const USB_DT_INTERFACE: u8 = 0x04;
const USB_DT_ENDPOINT: u8 = 0x05;

const USB_DT_DEVICE_SIZE: usize = 18;
const USB_DT_CONFIG_SIZE: usize = 9;
const USB_DT_INTERFACE_SIZE: usize = 9;
const USB_DT_ENDPOINT_SIZE: usize = 7;

/// Fields extracted from a validated hardware `UsbDeviceConnection.getRawDescriptors()` blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedDeviceDescriptor {
    pub bcd_usb: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub max_packet_size0: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub num_configurations: u8,
    pub first_config_value: u8,
}

/// Validates and parses the leading 18-byte USB device descriptor (and optional first
/// configuration's `bConfigurationValue`) from a raw hardware descriptor stream.
pub fn parse_raw_descriptors(raw: &[u8]) -> Option<ParsedDeviceDescriptor> {
    if raw.len() < USB_DT_DEVICE_SIZE
        || raw[0] != USB_DT_DEVICE_SIZE as u8
        || raw[1] != USB_DT_DEVICE
    {
        return None;
    }
    let bcd_usb = u16::from_le_bytes([raw[2], raw[3]]);
    let device_class = raw[4];
    let device_subclass = raw[5];
    let device_protocol = raw[6];
    let max_packet_size0 = raw[7];
    let vendor_id = u16::from_le_bytes([raw[8], raw[9]]);
    let product_id = u16::from_le_bytes([raw[10], raw[11]]);
    let bcd_device = u16::from_le_bytes([raw[12], raw[13]]);
    let num_configurations = raw[17];

    let mut first_config_value = 0u8;
    let mut offset = USB_DT_DEVICE_SIZE;
    while offset + 2 <= raw.len() {
        let len = usize::from(raw[offset]);
        let dtype = raw[offset + 1];
        if len < 2 || offset + len > raw.len() {
            break;
        }
        if dtype == USB_DT_CONFIG && len >= USB_DT_CONFIG_SIZE {
            first_config_value = raw[offset + 5];
            break;
        }
        offset += len;
    }

    Some(ParsedDeviceDescriptor {
        bcd_usb,
        device_class,
        device_subclass,
        device_protocol,
        max_packet_size0,
        vendor_id,
        product_id,
        bcd_device,
        num_configurations,
        first_config_value,
    })
}

/// Infers a conservative Linux `enum usb_device_speed` default from `bcdUSB` before the
/// device has been opened for `USBDEVFS_GET_SPEED`.
pub fn infer_speed_from_bcd_usb(bcd_usb: u16) -> u8 {
    match bcd_usb {
        0x0310.. => USB_SPEED_SUPER_PLUS,
        0x0300..=0x030f => USB_SPEED_SUPER,
        0x0200..=0x02ff => USB_SPEED_HIGH,
        0x0100..=0x01ff => USB_SPEED_FULL,
        _ => USB_SPEED_UNKNOWN,
    }
}

/// Default `bMaxPacketSize0` implied by `bcdUSB` when hardware raw descriptors are unavailable.
pub fn default_max_packet_size0(bcd_usb: u16) -> u8 {
    if bcd_usb >= 0x0300 {
        9 // USB 3.x encodes 2^9 = 512 bytes.
    } else if bcd_usb >= 0x0200 {
        64
    } else {
        8
    }
}

/// Synthesizes canonical Linux `sysfs`/`usbdev_read` binary descriptors (18-byte device
/// descriptor followed by all configuration, interface, and endpoint descriptors) from
/// structured Android `UsbDevice` metadata so `libusb` and `lsusb` can enumerate without
/// opening hardware or prompting for permission.
pub fn synthesize_raw_descriptors(snap: &NativeUsbDeviceSnapshot) -> Vec<u8> {
    let bcd_usb = if snap.bcd_usb == 0 {
        0x0200
    } else {
        snap.bcd_usb
    };
    let max_pkt0 = default_max_packet_size0(bcd_usb);
    let num_configs = u8::try_from(snap.configs.len()).unwrap_or(u8::MAX);
    let i_manufacturer = u8::from(!snap.manufacturer.is_empty());
    let i_product = if snap.product.is_empty() { 0 } else { 2 };
    let i_serial = if snap.serial.is_empty() { 0 } else { 3 };

    let mut out = Vec::with_capacity(USB_DT_DEVICE_SIZE + snap.configs.len() * 32);
    out.push(USB_DT_DEVICE_SIZE as u8);
    out.push(USB_DT_DEVICE);
    out.extend_from_slice(&bcd_usb.to_le_bytes());
    out.push(snap.device_class);
    out.push(snap.device_subclass);
    out.push(snap.device_protocol);
    out.push(max_pkt0);
    out.extend_from_slice(&snap.vendor_id.to_le_bytes());
    out.extend_from_slice(&snap.product_id.to_le_bytes());
    out.extend_from_slice(&snap.bcd_device.to_le_bytes());
    out.push(i_manufacturer);
    out.push(i_product);
    out.push(i_serial);
    out.push(num_configs);

    for (idx, cfg) in snap.configs.iter().enumerate() {
        append_config_descriptor(&mut out, cfg, idx);
    }
    out
}

fn append_config_descriptor(out: &mut Vec<u8>, cfg: &NativeUsbConfig, cfg_idx: usize) {
    let cfg_value = if cfg.config_value == 0 {
        u8::try_from(cfg_idx + 1).unwrap_or(1)
    } else {
        cfg.config_value
    };
    let mut unique_ifaces = BTreeMap::<u8, ()>::new();
    let mut body = Vec::new();
    for iface in &cfg.interfaces {
        unique_ifaces.insert(iface.iface_number, ());
        body.push(USB_DT_INTERFACE_SIZE as u8);
        body.push(USB_DT_INTERFACE);
        body.push(iface.iface_number);
        body.push(iface.alt_setting);
        body.push(u8::try_from(iface.endpoints.len()).unwrap_or(u8::MAX));
        body.push(iface.iface_class);
        body.push(iface.iface_subclass);
        body.push(iface.iface_protocol);
        body.push(0); // iInterface

        for ep in &iface.endpoints {
            body.push(USB_DT_ENDPOINT_SIZE as u8);
            body.push(USB_DT_ENDPOINT);
            body.push(ep.address);
            body.push(ep.attributes);
            body.extend_from_slice(&ep.max_packet_size.to_le_bytes());
            body.push(ep.interval);
        }
    }

    let total_len = u16::try_from(USB_DT_CONFIG_SIZE + body.len()).unwrap_or(u16::MAX);
    let num_ifaces = u8::try_from(unique_ifaces.len()).unwrap_or(u8::MAX);
    let max_power_2ma = u8::try_from(cfg.max_power_ma / 2).unwrap_or(u8::MAX);
    let attributes = cfg.attributes | 0x80; // Bit 7 is reserved 1 in USB 1.1/2.0/3.x.

    out.push(USB_DT_CONFIG_SIZE as u8);
    out.push(USB_DT_CONFIG);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.push(num_ifaces);
    out.push(cfg_value);
    out.push(0); // iConfiguration
    out.push(attributes);
    out.push(max_power_2ma);
    out.extend_from_slice(&body);
}

/// Extracts active-configuration interface summaries deduplicated by interface number
/// (preferring `alt_setting == 0`, matching Linux sysfs `<dev>:<cfg>.<iface>` directories).
pub fn extract_active_interfaces(
    snap: &NativeUsbDeviceSnapshot,
    active_config: u8,
) -> Vec<UsbInterfaceWire> {
    let selected = snap
        .configs
        .iter()
        .find(|c| active_config != 0 && c.config_value == active_config)
        .or_else(|| snap.configs.first());
    let Some(cfg) = selected else {
        return Vec::new();
    };
    let cfg_value = if cfg.config_value != 0 {
        cfg.config_value
    } else if active_config != 0 {
        active_config
    } else {
        1
    };

    let mut by_iface = BTreeMap::<u8, UsbInterfaceWire>::new();
    for iface in &cfg.interfaces {
        let replace = match by_iface.get(&iface.iface_number) {
            None => true,
            Some(prev) => iface.alt_setting < prev.alt_setting,
        };
        if replace {
            by_iface.insert(
                iface.iface_number,
                UsbInterfaceWire {
                    config_value: cfg_value,
                    iface_number: iface.iface_number,
                    alt_setting: iface.alt_setting,
                    iface_class: iface.iface_class,
                    iface_subclass: iface.iface_subclass,
                    iface_protocol: iface.iface_protocol,
                    num_endpoints: u8::try_from(iface.endpoints.len()).unwrap_or(u8::MAX),
                    iface_name: iface.iface_name.clone(),
                },
            );
        }
    }
    by_iface.into_values().collect()
}
