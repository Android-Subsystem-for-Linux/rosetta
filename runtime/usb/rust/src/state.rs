//! Central attached USB device registry, bus/devnum/port allocator, and per-client lease tracking.

use std::collections::{BTreeMap, HashMap, HashSet};

use asl_dbus_contracts::usb::{USB_SPEED_UNKNOWN, UsbDeviceWire};

use crate::descriptors::{
    default_max_packet_size0, extract_active_interfaces, infer_speed_from_bcd_usb,
    parse_raw_descriptors, synthesize_raw_descriptors,
};
use crate::protocol::NativeUsbDeviceSnapshot;

pub const MAX_USB_BUS: u8 = 64;
pub const MIN_USB_DEV: u8 = 2; // devnum 1 is reserved for the synthetic root hub usb<B>.
pub const MAX_USB_DEV: u8 = 127;
pub const MAX_USB_PORT: u8 = 127;

#[derive(Clone, Debug)]
pub enum UsbEvent {
    Added(UsbDeviceWire),
    Updated(UsbDeviceWire),
    Removed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveCounts {
    pub connections: u32,
    pub leases: u32,
}

/// Owns the live USB device table, deterministic `(bus_num, dev_num, port_num)` allocation,
/// and per-connection open-device lease ownership.
pub struct UsbRegistry {
    devices: BTreeMap<u32, UsbDeviceWire>,
    used_bus_dev: HashSet<(u8, u8)>,
    used_ports: HashMap<u8, HashSet<u8>>,
    next_lease_id: u64,
    leases_by_id: HashMap<u64, u64>,          // lease_id -> client_id
    leases_by_client: HashMap<u64, Vec<u64>>, // client_id -> lease_ids
    connected_clients: HashSet<u64>,
}

impl Default for UsbRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl UsbRegistry {
    pub fn new() -> Self {
        Self {
            devices: BTreeMap::new(),
            used_bus_dev: HashSet::new(),
            used_ports: HashMap::new(),
            next_lease_id: 1,
            leases_by_id: HashMap::new(),
            leases_by_client: HashMap::new(),
            connected_clients: HashSet::new(),
        }
    }

    pub fn list_devices(&self) -> Vec<UsbDeviceWire> {
        self.devices.values().cloned().collect()
    }

    pub fn get_device(&self, device_id: u32) -> Option<UsbDeviceWire> {
        self.devices.get(&device_id).cloned()
    }

    pub fn active_counts(&self) -> ActiveCounts {
        ActiveCounts {
            connections: u32::try_from(self.connected_clients.len()).unwrap_or(u32::MAX),
            leases: u32::try_from(self.leases_by_id.len()).unwrap_or(u32::MAX),
        }
    }

    pub fn on_client_connected(&mut self, client_id: u64) -> ActiveCounts {
        self.connected_clients.insert(client_id);
        self.active_counts()
    }

    pub fn on_client_disconnected(&mut self, client_id: u64) -> ActiveCounts {
        self.connected_clients.remove(&client_id);
        if let Some(leases) = self.leases_by_client.remove(&client_id) {
            for lease_id in leases {
                self.leases_by_id.remove(&lease_id);
            }
        }
        self.active_counts()
    }

    pub fn register_lease(&mut self, client_id: u64) -> (u64, ActiveCounts) {
        let lease_id = self.next_lease_id;
        self.next_lease_id = self.next_lease_id.saturating_add(1);
        self.leases_by_id.insert(lease_id, client_id);
        self.leases_by_client
            .entry(client_id)
            .or_default()
            .push(lease_id);
        (lease_id, self.active_counts())
    }

    pub fn release_lease(&mut self, client_id: u64, lease_id: u64) -> ActiveCounts {
        if self.leases_by_id.get(&lease_id) == Some(&client_id) {
            self.leases_by_id.remove(&lease_id);
            if let Some(list) = self.leases_by_client.get_mut(&client_id) {
                list.retain(|&id| id != lease_id);
                if list.is_empty() {
                    self.leases_by_client.remove(&client_id);
                }
            }
        }
        self.active_counts()
    }

    /// Inserts or updates a device from an Android `UsbDevice` snapshot.
    /// Returns the emitted `UsbEvent` (`Added`, `Updated`, or `None` if unchanged).
    pub fn upsert_device(&mut self, snap: NativeUsbDeviceSnapshot) -> Option<UsbEvent> {
        if let Some(existing) = self.devices.get_mut(&snap.device_id) {
            let mut next = existing.clone();
            next.has_permission = snap.has_permission;
            if !snap.manufacturer.is_empty() {
                next.manufacturer = snap.manufacturer;
            }
            if !snap.product.is_empty() {
                next.product = snap.product;
            }
            if !snap.serial.is_empty() {
                next.serial = snap.serial;
            }
            if next == *existing {
                return None;
            }
            *existing = next.clone();
            return Some(UsbEvent::Updated(next));
        }

        let (bus_num, dev_num) = self.alloc_bus_dev(snap.bus_num, snap.dev_num)?;
        let port_num = self.alloc_port(bus_num)?;

        let bcd_usb = if snap.bcd_usb == 0 {
            0x0200
        } else {
            snap.bcd_usb
        };
        let active_config = snap
            .configs
            .first()
            .map(|c| {
                if c.config_value != 0 {
                    c.config_value
                } else {
                    1
                }
            })
            .unwrap_or(0);
        let raw_descriptors = synthesize_raw_descriptors(&snap);
        let interfaces = extract_active_interfaces(&snap, active_config);

        let wire = UsbDeviceWire {
            device_id: snap.device_id,
            bus_num,
            dev_num,
            port_num,
            vendor_id: snap.vendor_id,
            product_id: snap.product_id,
            bcd_device: snap.bcd_device,
            bcd_usb,
            device_class: snap.device_class,
            device_subclass: snap.device_subclass,
            device_protocol: snap.device_protocol,
            max_packet_size0: default_max_packet_size0(bcd_usb),
            num_configurations: u8::try_from(snap.configs.len()).unwrap_or(u8::MAX),
            active_config,
            speed_code: infer_speed_from_bcd_usb(bcd_usb),
            has_permission: snap.has_permission,
            manufacturer: snap.manufacturer,
            product: snap.product,
            serial: snap.serial,
            raw_descriptors,
            interfaces,
        };

        self.used_bus_dev.insert((bus_num, dev_num));
        self.used_ports.entry(bus_num).or_default().insert(port_num);
        self.devices.insert(snap.device_id, wire.clone());
        Some(UsbEvent::Added(wire))
    }

    /// Removes a detached device and frees its `(bus_num, dev_num)` and `port_num`.
    pub fn remove_device(&mut self, device_id: u32) -> Option<UsbEvent> {
        let removed = self.devices.remove(&device_id)?;
        let bus = removed.bus_num;
        let dev = removed.dev_num;
        let port = removed.port_num;
        self.used_bus_dev.remove(&(bus, dev));
        if let Some(ports) = self.used_ports.get_mut(&bus) {
            ports.remove(&port);
            if ports.is_empty() {
                self.used_ports.remove(&bus);
            }
        }
        Some(UsbEvent::Removed(device_id))
    }

    /// Enriches a device entry with hardware-exact raw descriptors, serial number, and
    /// kernel-reported link speed after `UsbManager.openDevice()` succeeds.
    /// Returns `(current_wire, changed)`.
    pub fn enrich_from_open(
        &mut self,
        device_id: u32,
        raw_descriptors: &[u8],
        serial: &str,
        speed_code: u8,
    ) -> Option<(UsbDeviceWire, bool)> {
        let entry = self.devices.get_mut(&device_id)?;
        let mut next = entry.clone();
        next.has_permission = true;
        if !serial.is_empty() {
            next.serial = serial.to_owned();
        }
        if speed_code != USB_SPEED_UNKNOWN {
            next.speed_code = speed_code;
        }
        if let Some(parsed) = parse_raw_descriptors(raw_descriptors) {
            next.bcd_usb = parsed.bcd_usb;
            next.device_class = parsed.device_class;
            next.device_subclass = parsed.device_subclass;
            next.device_protocol = parsed.device_protocol;
            next.max_packet_size0 = parsed.max_packet_size0;
            next.vendor_id = parsed.vendor_id;
            next.product_id = parsed.product_id;
            next.bcd_device = parsed.bcd_device;
            next.num_configurations = parsed.num_configurations;
            if next.active_config == 0 && parsed.first_config_value != 0 {
                next.active_config = parsed.first_config_value;
            }
            next.raw_descriptors = raw_descriptors.to_vec();
        }
        let changed = next != *entry;
        if changed {
            *entry = next.clone();
        }
        Some((next, changed))
    }

    fn alloc_bus_dev(&self, preferred_bus: u8, preferred_dev: u8) -> Option<(u8, u8)> {
        if (1..=MAX_USB_BUS).contains(&preferred_bus)
            && (MIN_USB_DEV..=MAX_USB_DEV).contains(&preferred_dev)
            && !self.used_bus_dev.contains(&(preferred_bus, preferred_dev))
        {
            return Some((preferred_bus, preferred_dev));
        }
        let start_bus = if (1..=MAX_USB_BUS).contains(&preferred_bus) {
            preferred_bus
        } else {
            1
        };
        for offset in 0..MAX_USB_BUS {
            let bus =
                ((u16::from(start_bus - 1) + u16::from(offset)) % u16::from(MAX_USB_BUS)) as u8 + 1;
            for dev in MIN_USB_DEV..=MAX_USB_DEV {
                if !self.used_bus_dev.contains(&(bus, dev)) {
                    return Some((bus, dev));
                }
            }
        }
        None
    }

    fn alloc_port(&self, bus_num: u8) -> Option<u8> {
        let used = self.used_ports.get(&bus_num);
        (1..=MAX_USB_PORT).find(|port| used.is_none_or(|set| !set.contains(port)))
    }
}
