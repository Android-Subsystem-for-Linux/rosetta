//! Shared BlueZ `gatt_db` + `bt_att` + disconnect/Arc lifecycle helper used by both
//! `GattServerBridge` and `GattClientBridge` on the single `asl-bt-reactor` thread.

use std::{
    ffi::{c_uint, c_void},
    sync::Arc,
};

use asl_bluez::sys;

/// Owns a live `(gatt_db, bt_att, disconnect_id)` pair plus the leaked callback `Arc` raw pointer.
pub(crate) struct BluezAttHandle<T> {
    pub db: *mut sys::gatt_db,
    pub att: *mut sys::bt_att,
    disconnect_id: c_uint,
    cb_arc_raw: *const T,
}

// SAFETY: All raw BlueZ pointers are dereferenced exclusively on the single `asl-bt-reactor` thread;
// `Send` only transfers ownership into reactor teardown closures.
unsafe impl<T: Send + Sync> Send for BluezAttHandle<T> {}

impl<T> BluezAttHandle<T> {
    /// Creates `gatt_db` and `bt_att` around `raw_fd` (taking ownership of `raw_fd`), runs
    /// `populate_db` before creating `bt_att`, and registers `on_disconnect`.
    ///
    /// # Safety
    /// Must execute exclusively on the `asl-bt-reactor` thread.
    pub unsafe fn open(
        inner: &Arc<T>,
        raw_fd: i32,
        populate_db: impl FnOnce(*mut sys::gatt_db, *mut c_void),
        on_disconnect: sys::bt_att_disconnect_func_t,
    ) -> Result<Self, String> {
        let cb_arc_raw = Arc::into_raw(Arc::clone(inner));
        let user_data = cb_arc_raw.cast_mut().cast::<c_void>();

        // SAFETY: Caller guarantees execution on `asl-bt-reactor`.
        unsafe {
            let db = sys::gatt_db_new();
            if db.is_null() {
                libc::close(raw_fd);
                drop(Arc::from_raw(cb_arc_raw));
                return Err("gatt_db_new returned null".to_owned());
            }
            populate_db(db, user_data);

            let att = sys::bt_att_new(raw_fd, true);
            if att.is_null() {
                libc::close(raw_fd);
                sys::gatt_db_unref(db);
                drop(Arc::from_raw(cb_arc_raw));
                return Err(format!("bt_att_new failed for fd={raw_fd}"));
            }
            sys::bt_att_set_close_on_unref(att, true);
            let disconnect_id =
                sys::bt_att_register_disconnect(att, on_disconnect, user_data, None);
            Ok(Self {
                db,
                att,
                disconnect_id,
                cb_arc_raw,
            })
        }
    }

    pub fn user_data(&self) -> *mut c_void {
        self.cb_arc_raw.cast_mut().cast::<c_void>()
    }

    /// Releases `bt_att`, `gatt_db`, and the leaked callback `Arc`.
    ///
    /// # Safety
    /// Must execute exclusively on the `asl-bt-reactor` thread after any server/client unref.
    pub unsafe fn teardown(self) {
        // SAFETY: Caller guarantees reactor thread and balances `open`.
        unsafe {
            if self.disconnect_id != 0 {
                sys::bt_att_unregister_disconnect(self.att, self.disconnect_id);
            }
            sys::bt_att_unref(self.att);
            sys::gatt_db_unref(self.db);
            drop(Arc::from_raw(self.cb_arc_raw));
        }
    }
}

/// Clones the `Arc<T>` stored behind `BluezAttHandle::cb_arc_raw`.
///
/// # Safety
/// `user_data` must be a live `cb_arc_raw` pointer on `asl-bt-reactor`.
pub(crate) unsafe fn clone_arc_from_raw<T>(user_data: *mut c_void) -> Arc<T> {
    let ptr = user_data.cast::<T>();
    // SAFETY: Caller guarantees `ptr` points to a live `Arc<T>`.
    unsafe {
        Arc::increment_strong_count(ptr);
        Arc::from_raw(ptr)
    }
}

/// Borrows `&T` stored behind `BluezAttHandle::cb_arc_raw`.
///
/// # Safety
/// `user_data` must be a live `cb_arc_raw` pointer on `asl-bt-reactor`.
pub(crate) unsafe fn ref_from_raw<'a, T>(user_data: *mut c_void) -> &'a T {
    // SAFETY: Caller guarantees `user_data` points to a live `T` for `'a`.
    unsafe { &*user_data.cast::<T>() }
}
