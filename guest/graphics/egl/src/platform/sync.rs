use super::*;

fn resolve_display(d: EGLDisplay) -> Option<EGLDisplay> {
    if d.is_null() {
        backend::error(e::BAD_DISPLAY);
        return None;
    }
    display::target(d, ptr::null(), &[])
}

pub unsafe fn CreateSync(
    d: EGLDisplay,
    sync_type: EGLenum,
    attrib_list: *const EGLAttrib,
) -> EGLSync {
    let Some(raw) = resolve_display(d) else {
        return ptr::null();
    };
    // SAFETY: caller supplies null or an EGL_NONE-terminated EGLAttrib pair list.
    let pairs = match unsafe { collect_attr_pairs(attrib_list) } {
        Ok(p) => p,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    let narrowed = match crate::logic::prepare_create_sync_attrs(sync_type, &pairs) {
        Ok(a) => a,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    let (khr_type, attr_ptr) = match narrowed.as_ref() {
        None => (e::SYNC_FENCE_KHR, ptr::null()),
        Some(attrs) => (e::SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr()),
    };
    let sync = call!(CreateSyncKHR, ptr::null(), raw, khr_type, attr_ptr);
    display::sync(d, sync, true);
    sync
}

pub unsafe fn CreateSyncKHR(
    d: EGLDisplay,
    sync_type: EGLenum,
    attrib_list: *const EGLint,
) -> EGLSyncKHR {
    let Some(raw) = resolve_display(d) else {
        return ptr::null();
    };
    let sync = call!(CreateSyncKHR, ptr::null(), raw, sync_type, attrib_list);
    display::sync(d, sync, true);
    sync
}

pub unsafe fn DestroySync(d: EGLDisplay, sync: EGLSync) -> EGLBoolean {
    let Some(raw) = resolve_display(d) else {
        return e::FALSE;
    };
    let r = call!(DestroySyncKHR, e::FALSE, raw, sync);
    if r != e::FALSE {
        display::sync(d, sync, false);
    }
    r
}

pub unsafe fn DestroySyncKHR(d: EGLDisplay, sync: EGLSyncKHR) -> EGLBoolean {
    // SAFETY: EGL 1.5 EGLSync shares handles with EGLSyncKHR in this implementation.
    unsafe { DestroySync(d, sync) }
}

pub unsafe fn ClientWaitSync(
    d: EGLDisplay,
    sync: EGLSync,
    flags: EGLint,
    timeout: EGLTime,
) -> EGLint {
    let Some(raw) = resolve_display(d) else {
        return e::FALSE as EGLint;
    };
    if let Err(err) = crate::logic::validate_client_wait_sync_flags(flags) {
        backend::error(err);
        return e::FALSE as EGLint;
    }
    call!(
        ClientWaitSyncKHR,
        e::FALSE as EGLint,
        raw,
        sync,
        flags,
        timeout
    )
}

pub unsafe fn WaitSync(d: EGLDisplay, sync: EGLSync, flags: EGLint) -> EGLBoolean {
    let Some(raw) = resolve_display(d) else {
        return e::FALSE;
    };
    if flags != 0 {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    let current_ctx = call!(GetCurrentContext, e::FALSE);
    if current_ctx.is_null() {
        backend::error(e::BAD_MATCH);
        return e::FALSE;
    }
    if call!(WaitSyncKHR, 0, raw, sync, 0) != 0 {
        e::TRUE
    } else {
        e::FALSE
    }
}

pub unsafe fn GetSyncAttrib(
    d: EGLDisplay,
    sync: EGLSync,
    attribute: EGLint,
    value: *mut EGLAttrib,
) -> EGLBoolean {
    let Some(raw) = resolve_display(d) else {
        return e::FALSE;
    };
    if value.is_null() {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    let mut tmp: EGLint = 0;
    let ok = call!(GetSyncAttribKHR, e::FALSE, raw, sync, attribute, &mut tmp);
    if ok != e::FALSE {
        // SAFETY: `value` is verified non-null above.
        unsafe { *value = tmp as EGLAttrib };
    }
    ok
}
