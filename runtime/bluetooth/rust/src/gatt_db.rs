//! Bidirectional conversion between UniFFI `NativeGattDatabase` and BlueZ `gatt_db`.

use std::{ffi::c_void, ptr};

use asl_bluez::{format_bt_uuid, parse_bt_uuid, sys};

use crate::types::{
    NativeGattCharacteristic, NativeGattDatabase, NativeGattDescriptor, NativeGattService,
};

const GAP_SERVICE_UUID: &str = "00001800-0000-1000-8000-00805f9b34fb";
const GATT_SERVICE_UUID: &str = "00001801-0000-1000-8000-00805f9b34fb";

/// Populates a BlueZ `gatt_db` from `spec` preserving Android's sparse attribute handles.
///
/// # Safety
/// Must run on `asl-bt-reactor` with a live `db` and `user_data` valid for `read_cb`/`write_cb`.
pub(crate) unsafe fn populate_gatt_db(
    db: *mut sys::gatt_db,
    spec: &NativeGattDatabase,
    read_cb: sys::gatt_db_read_t,
    write_cb: sys::gatt_db_write_t,
    user_data: *mut c_void,
) {
    let perms = sys::BT_ATT_PERM_READ | sys::BT_ATT_PERM_WRITE;
    for svc in &spec.services {
        let Ok(svc_uuid) = parse_bt_uuid(&svc.uuid) else {
            continue;
        };
        let start = svc.start_handle as u16;
        let mut end = svc.end_handle.max(svc.start_handle) as u16;
        for ch in &svc.characteristics {
            end = end
                .max(ch.declaration_handle as u16)
                .max(ch.value_handle as u16);
            for d in &ch.descriptors {
                end = end.max(d.handle as u16);
            }
        }
        let num_handles = end.saturating_sub(start).saturating_add(1);
        // SAFETY: Caller guarantees reactor thread and valid `db`.
        let svc_attr = unsafe {
            sys::gatt_db_insert_service(db, start, &raw const svc_uuid, svc.primary, num_handles)
        };
        if svc_attr.is_null() {
            continue;
        }
        for ch in &svc.characteristics {
            let Ok(ch_uuid) = parse_bt_uuid(&ch.uuid) else {
                continue;
            };
            // SAFETY: Valid `svc_attr` and aligned `ch_uuid`.
            unsafe {
                sys::gatt_db_service_insert_characteristic(
                    svc_attr,
                    ch.declaration_handle as u16,
                    ch.value_handle as u16,
                    &raw const ch_uuid,
                    perms,
                    ch.properties as u8,
                    read_cb,
                    write_cb,
                    user_data,
                );
            }
            for desc in &ch.descriptors {
                let Ok(desc_uuid) = parse_bt_uuid(&desc.uuid) else {
                    continue;
                };
                // SAFETY: Valid `svc_attr` and aligned `desc_uuid`.
                unsafe {
                    sys::gatt_db_service_insert_descriptor(
                        svc_attr,
                        desc.handle as u16,
                        &raw const desc_uuid,
                        perms,
                        read_cb,
                        write_cb,
                        user_data,
                    );
                }
            }
        }
        // SAFETY: Valid `svc_attr`.
        unsafe { sys::gatt_db_service_set_active(svc_attr, true) };
    }
}

struct ExportCtx {
    db: *mut sys::gatt_db,
    database: NativeGattDatabase,
}

struct ServiceExportCtx<'a> {
    db: *mut sys::gatt_db,
    service: &'a mut NativeGattService,
}

/// Exports all non-GAP/GATT services discovered in BlueZ `gatt_db` into `NativeGattDatabase`.
///
/// # Safety
/// Must run on `asl-bt-reactor` with a live `db`.
pub(crate) unsafe fn export_gatt_db(db: *mut sys::gatt_db) -> NativeGattDatabase {
    let mut ctx = ExportCtx {
        db,
        database: NativeGattDatabase::default(),
    };
    // SAFETY: Caller guarantees reactor thread and live `db`.
    unsafe {
        sys::gatt_db_foreach_service(
            db,
            ptr::null(),
            Some(collect_service),
            (&raw mut ctx).cast(),
        );
    }
    ctx.database
}

unsafe extern "C" fn collect_desc(attrib: *mut sys::gatt_db_attribute, user_data: *mut c_void) {
    // SAFETY: `user_data` points to `NativeGattCharacteristic` on the stack.
    let ch = unsafe { &mut *user_data.cast::<NativeGattCharacteristic>() };
    // SAFETY: Valid `attrib` from `gatt_db_service_foreach_desc`.
    let (handle, perms, uuid_ptr) = unsafe {
        (
            sys::gatt_db_attribute_get_handle(attrib),
            sys::gatt_db_attribute_get_permissions(attrib),
            sys::gatt_db_attribute_get_type(attrib),
        )
    };
    if !uuid_ptr.is_null() {
        // SAFETY: `uuid_ptr` is non-null and owned by `gatt_db`.
        ch.descriptors.push(NativeGattDescriptor {
            handle: u32::from(handle),
            uuid: format_bt_uuid(unsafe { &*uuid_ptr }),
            permissions: perms,
        });
    }
}

unsafe extern "C" fn collect_char(attrib: *mut sys::gatt_db_attribute, user_data: *mut c_void) {
    // SAFETY: `user_data` points to `ServiceExportCtx` on the stack.
    let ctx = unsafe { &mut *user_data.cast::<ServiceExportCtx<'_>>() };
    let (mut decl_h, mut val_h, mut props) = (0u16, 0u16, 0u8);
    // SAFETY: All-zero `bt_uuid_t` is valid before BlueZ populates it.
    let mut uuid: sys::bt_uuid_t = unsafe { std::mem::zeroed() };
    // SAFETY: Valid `attrib` and aligned out-pointers.
    if !unsafe {
        sys::gatt_db_attribute_get_char_data(
            attrib,
            &raw mut decl_h,
            &raw mut val_h,
            &raw mut props,
            ptr::null_mut(),
            &raw mut uuid,
        )
    } {
        return;
    }
    // `gatt_db_service_foreach_char` yields the characteristic DECLARATION attribute (which
    // hardcodes `BT_ATT_PERM_READ`); read permissions from the VALUE attribute at `val_h`.
    // SAFETY: `ctx.db` is live on `asl-bt-reactor`.
    let val_attrib = unsafe { sys::gatt_db_get_attribute(ctx.db, val_h) };
    let perms = if val_attrib.is_null() {
        0
    } else {
        // SAFETY: `val_attrib` is a valid attribute owned by `ctx.db`.
        unsafe { sys::gatt_db_attribute_get_permissions(val_attrib) }
    };
    let mut ch = NativeGattCharacteristic {
        declaration_handle: u32::from(decl_h),
        value_handle: u32::from(val_h),
        uuid: format_bt_uuid(&uuid),
        properties: u32::from(props),
        permissions: perms,
        descriptors: Vec::new(),
    };
    // SAFETY: Valid `attrib` and live `&mut ch`.
    unsafe { sys::gatt_db_service_foreach_desc(attrib, Some(collect_desc), (&raw mut ch).cast()) };
    ctx.service.characteristics.push(ch);
}

unsafe extern "C" fn collect_service(attrib: *mut sys::gatt_db_attribute, user_data: *mut c_void) {
    // SAFETY: `user_data` points to `ExportCtx` on the stack.
    let ctx = unsafe { &mut *user_data.cast::<ExportCtx>() };
    let (mut start_h, mut end_h, mut primary) = (0u16, 0u16, false);
    // SAFETY: All-zero `bt_uuid_t` is valid before BlueZ populates it.
    let mut uuid: sys::bt_uuid_t = unsafe { std::mem::zeroed() };
    // SAFETY: Valid `attrib` and aligned out-pointers.
    if !unsafe {
        sys::gatt_db_attribute_get_service_data(
            attrib,
            &raw mut start_h,
            &raw mut end_h,
            &raw mut primary,
            &raw mut uuid,
        )
    } {
        return;
    }
    let uuid_str = format_bt_uuid(&uuid);
    // Android `BluetoothGattServer` exposes GAP (0x1800) & GATT (0x1801) automatically.
    if uuid_str.eq_ignore_ascii_case(GAP_SERVICE_UUID)
        || uuid_str.eq_ignore_ascii_case(GATT_SERVICE_UUID)
    {
        return;
    }
    let mut svc = NativeGattService {
        start_handle: u32::from(start_h),
        end_handle: u32::from(end_h),
        uuid: uuid_str,
        primary,
        characteristics: Vec::new(),
    };
    let mut svc_ctx = ServiceExportCtx {
        db: ctx.db,
        service: &mut svc,
    };
    // SAFETY: Valid `attrib` and live `svc_ctx`.
    unsafe {
        sys::gatt_db_service_foreach_char(attrib, Some(collect_char), (&raw mut svc_ctx).cast());
    }
    ctx.database.services.push(svc);
}

#[cfg(test)]
mod tests {
    use super::*;
    use asl_bluez::BluezReactor;

    #[test]
    fn export_gatt_db_reads_characteristic_value_permissions_not_declaration_permissions() {
        let (mut reactor, poster) = BluezReactor::start().expect("start reactor");
        let exported = poster
            .call_sync(|| {
                let svc_uuid = parse_bt_uuid("180d").unwrap();
                let u_read = parse_bt_uuid("2a37").unwrap();
                let u_write = parse_bt_uuid("2a38").unwrap();
                let u_enc_write = parse_bt_uuid("2a39").unwrap();
                let u_notify_discovered = parse_bt_uuid("2a3a").unwrap();
                let u_notify_none = parse_bt_uuid("2a3b").unwrap();
                let u_cccd = parse_bt_uuid("2902").unwrap();

                // SAFETY: Executing exclusively on `asl-bt-reactor`.
                unsafe {
                    let db = sys::gatt_db_new();
                    assert!(!db.is_null());
                    let svc =
                        sys::gatt_db_insert_service(db, 0x0010, &raw const svc_uuid, true, 20);
                    assert!(!svc.is_null());

                    sys::gatt_db_service_add_characteristic(
                        svc,
                        &raw const u_read,
                        sys::BT_ATT_PERM_READ,
                        sys::BT_GATT_CHRC_PROP_READ as u8,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    sys::gatt_db_service_add_characteristic(
                        svc,
                        &raw const u_write,
                        sys::BT_ATT_PERM_WRITE,
                        sys::BT_GATT_CHRC_PROP_WRITE as u8,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    sys::gatt_db_service_add_characteristic(
                        svc,
                        &raw const u_enc_write,
                        sys::BT_ATT_PERM_WRITE | sys::BT_ATT_PERM_WRITE_ENCRYPT,
                        sys::BT_GATT_CHRC_PROP_WRITE as u8,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    // Mirrors `bt_gatt_client` remote discovery, which passes `permissions = 0`.
                    sys::gatt_db_service_add_characteristic(
                        svc,
                        &raw const u_notify_discovered,
                        0,
                        sys::BT_GATT_CHRC_PROP_NOTIFY as u8,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    sys::gatt_db_service_add_descriptor(
                        svc,
                        &raw const u_cccd,
                        sys::BT_ATT_PERM_READ | sys::BT_ATT_PERM_WRITE,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    sys::gatt_db_service_add_characteristic(
                        svc,
                        &raw const u_notify_none,
                        sys::BT_ATT_PERM_NONE,
                        sys::BT_GATT_CHRC_PROP_NOTIFY as u8,
                        None,
                        None,
                        ptr::null_mut(),
                    );
                    sys::gatt_db_service_set_active(svc, true);

                    let out = export_gatt_db(db);
                    sys::gatt_db_unref(db);
                    out
                }
            })
            .expect("export on reactor");
        reactor.stop();

        assert_eq!(exported.services.len(), 1);
        let chars = &exported.services[0].characteristics;
        assert_eq!(chars.len(), 5);

        assert_eq!(chars[0].permissions, sys::BT_ATT_PERM_READ);
        assert_eq!(chars[1].permissions, sys::BT_ATT_PERM_WRITE);
        assert_eq!(
            chars[2].permissions,
            sys::BT_ATT_PERM_WRITE | sys::BT_ATT_PERM_WRITE_ENCRYPT
        );
        assert_eq!(
            chars[3].permissions, 0,
            "discovered notify-only characteristic must not inherit declaration BT_ATT_PERM_READ"
        );
        assert_eq!(chars[3].descriptors.len(), 1);
        assert_eq!(
            chars[3].descriptors[0].permissions,
            sys::BT_ATT_PERM_READ | sys::BT_ATT_PERM_WRITE
        );
        assert_eq!(chars[4].permissions, sys::BT_ATT_PERM_NONE);
    }
}
