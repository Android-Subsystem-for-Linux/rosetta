//! Standard Bluetooth Core Spec Supplement (CSS) BLE AD TLV parser.

use bytes::Buf;

use crate::types::{NativeAdvertiseData, NativeManufacturerDataEntry, NativeServiceDataEntry};

fn short_uuid_16(u: u16) -> String {
    format!("0000{u:04x}-0000-1000-8000-00805f9b34fb")
}

/// Parses raw BLE Advertising / Scan Response TLV bytes into structured `NativeAdvertiseData`.
pub fn parse_ad_data(raw: &[u8]) -> NativeAdvertiseData {
    let mut out = NativeAdvertiseData::default();
    let mut cur = raw;

    while !cur.is_empty() {
        let len = usize::from(cur.get_u8());
        if len == 0 || len > cur.remaining() {
            break;
        }
        let ad_type = cur.get_u8();
        let data_len = len - 1;
        let data = &cur[..data_len];
        cur.advance(data_len);

        match ad_type {
            0x02 | 0x03 => {
                for &chunk in data.as_chunks::<2>().0 {
                    out.service_uuids
                        .push(short_uuid_16(u16::from_le_bytes(chunk)));
                }
            }
            0x06 | 0x07 => {
                for &chunk in data.as_chunks::<16>().0 {
                    let mut be = chunk;
                    be.reverse();
                    out.service_uuids
                        .push(uuid::Uuid::from_bytes(be).hyphenated().to_string());
                }
            }
            0x08 | 0x09 => out.include_device_name = true,
            0x0A => out.include_tx_power = true,
            0x16 if data.len() >= 2 => {
                let u16_val = u16::from_le_bytes([data[0], data[1]]);
                out.service_data.push(NativeServiceDataEntry {
                    uuid: short_uuid_16(u16_val),
                    data: data[2..].to_vec(),
                });
            }
            0xFF if data.len() >= 2 => {
                let mfg_id = u32::from(u16::from_le_bytes([data[0], data[1]]));
                out.manufacturer_data.push(NativeManufacturerDataEntry {
                    manufacturer_id: mfg_id,
                    data: data[2..].to_vec(),
                });
            }
            _ => {}
        }
    }

    out
}
