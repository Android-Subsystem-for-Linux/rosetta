use super::{
    config::Config,
    display::{Screen, X11, error, wire},
};
use crate::{
    api::{egl as e, glx as x, glx::types::*},
    glx::CURRENT,
};
use std::{
    collections::HashMap,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Window,
    Pixmap,
    Pbuffer,
}

pub(super) struct Surface {
    display: usize,
    pub(super) handle: usize,
    native_id: XID,
    config_id: i32,
    kind: Kind,
    largest: bool,
    preserved: bool,
    interval: AtomicI32,
    min: i32,
    max: i32,
    events: AtomicU64,
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: last Rust owner. EGL retains a surface which is still current.
        unsafe { e::eglDestroySurface(self.display as _, self.handle as _) };
    }
}

impl Surface {
    pub(super) fn apply_interval(&self) {
        if self.kind == Kind::Window {
            // SAFETY: caller just made this the EGL draw surface.
            unsafe { e::eglSwapInterval(self.display as _, self.interval.load(Ordering::Relaxed)) };
        }
    }

    fn query(&self, key: u32) -> Option<u32> {
        Some(match key {
            x::WIDTH | x::HEIGHT => {
                let mut v = 0;
                let native = if key == x::WIDTH { e::WIDTH } else { e::HEIGHT };
                // SAFETY: the Arc retains the EGL surface and output is a single integer.
                if unsafe {
                    e::eglQuerySurface(self.display as _, self.handle as _, native as i32, &mut v)
                } == 0
                {
                    return None;
                }
                v as u32
            }
            x::FBCONFIG_ID => self.config_id as _,
            x::PRESERVED_CONTENTS => self.preserved as _,
            x::LARGEST_PBUFFER => self.largest as _,
            x::EVENT_MASK => self.events.load(Ordering::Relaxed) as _,
            x::SWAP_INTERVAL_EXT => self.interval.load(Ordering::Relaxed) as _,
            x::MAX_SWAP_INTERVAL_EXT => self.max as _,
            _ => return None,
        })
    }
}

#[derive(Default)]
pub(super) struct Drawables(HashMap<XID, Arc<Surface>>);

impl Drawables {
    pub(super) fn contains(&self, id: XID) -> bool {
        self.0.contains_key(&id)
    }
    pub(super) fn clear(&mut self, _screen: &Screen) {
        self.0.clear()
    }
}

impl Screen {
    pub(super) fn surface(&self, id: XID, config: &Config) -> Option<Arc<Surface>> {
        if id == 0 {
            return None;
        }
        let mut map = self.drawables.lock().unwrap();
        if let Some(s) = map.0.get(&id) {
            return Some(Arc::clone(s));
        }
        if let Some(s) = map
            .0
            .values()
            .find(|s| s.kind == Kind::Window && s.native_id == id)
        {
            return Some(Arc::clone(s));
        }
        let surface = self.new_surface(config, Kind::Window, id, &[], false, false)?;
        map.0.insert(id, Arc::clone(&surface));
        Some(surface)
    }

    fn new_surface(
        &self,
        c: &Config,
        kind: Kind,
        native: XID,
        attrs: &[i32],
        largest: bool,
        preserved: bool,
    ) -> Option<Arc<Surface>> {
        let dpy = self.egl as _;
        let cfg = c.native as _;
        let bit = match kind {
            Kind::Window => x::WINDOW_BIT,
            Kind::Pixmap => x::PIXMAP_BIT,
            Kind::Pbuffer => x::PBUFFER_BIT,
        };
        if (c.drawable as u32) & bit == 0 {
            return None;
        }
        let attrs = if attrs.is_empty() {
            ptr::null()
        } else {
            attrs.as_ptr()
        };
        // SAFETY: the validated FBConfig belongs to dpy. For the EGL X11 platform,
        // legacy window and pixmap creation use the native XID by value.
        let handle = unsafe {
            match kind {
                Kind::Window => e::eglCreateWindowSurface(dpy, cfg, native, attrs),
                Kind::Pixmap => e::eglCreatePixmapSurface(dpy, cfg, native, attrs),
                Kind::Pbuffer => e::eglCreatePbufferSurface(dpy, cfg, attrs),
            }
        };
        if handle.is_null() {
            return None;
        }
        Some(Arc::new(Surface {
            display: self.egl,
            handle: handle as _,
            native_id: native,
            config_id: c.id,
            kind,
            largest,
            preserved,
            interval: AtomicI32::new(1i32.clamp(c.min_interval, c.max_interval)),
            min: c.min_interval,
            max: c.max_interval,
            events: AtomicU64::new(0),
        }))
    }
}

unsafe fn create(
    dpy: *mut Display,
    config: GLXFBConfig,
    kind: Kind,
    native: XID,
    attrs: *const i32,
    op: u32,
) -> XID {
    let Some((screen, i)) = Screen::from_config(dpy, config) else {
        error(dpy, op, wire::GLXBadFBConfig, true, config as _);
        return 0;
    };
    let (mut width, mut height, mut largest, mut preserved) = (0, 0, false, false);
    // SAFETY: GLX 1.3 drawable attributes are None-terminated key/value pairs.
    for (k, v) in unsafe { super::pairs(attrs) } {
        match (kind, k as u32) {
            (Kind::Pbuffer, x::PBUFFER_WIDTH) if v >= 0 => width = v,
            (Kind::Pbuffer, x::PBUFFER_HEIGHT) if v >= 0 => height = v,
            (Kind::Pbuffer, x::LARGEST_PBUFFER) if matches!(v, 0 | 1) => largest = v != 0,
            (Kind::Pbuffer, x::PRESERVED_CONTENTS) if matches!(v, 0 | 1) => preserved = v != 0,
            _ => {
                error(dpy, op, wire::BadValue, false, k as _);
                return 0;
            }
        }
    }
    let pb = [
        e::WIDTH as i32,
        width,
        e::HEIGHT as i32,
        height,
        e::LARGEST_PBUFFER as i32,
        largest as _,
        e::NONE as i32,
    ];
    let attrs = if kind == Kind::Pbuffer { &pb[..] } else { &[] };
    let Some(s) = screen.new_surface(&screen.configs[i], kind, native, attrs, largest, preserved)
    else {
        error(dpy, op, wire::BadMatch, false, native);
        return 0;
    };
    let Some(id) = X11::get().unwrap().id(dpy) else {
        error(dpy, op, wire::BadAlloc, false, native);
        return 0;
    };
    screen.drawables.lock().unwrap().0.insert(id, s);
    id
}

pub(crate) unsafe fn CreateWindow(
    d: *mut Display,
    c: GLXFBConfig,
    w: Window,
    a: *const i32,
) -> GLXWindow {
    // SAFETY: inherits glXCreateWindow's native XID and attribute-list contract.
    unsafe { create(d, c, Kind::Window, w, a, wire::X_GLXCreateWindow) }
}
pub(crate) unsafe fn CreatePixmap(
    d: *mut Display,
    c: GLXFBConfig,
    p: Pixmap,
    a: *const i32,
) -> GLXPixmap {
    // SAFETY: inherits glXCreatePixmap's native XID and attribute-list contract.
    unsafe { create(d, c, Kind::Pixmap, p, a, wire::X_GLXCreatePixmap) }
}
pub(crate) unsafe fn CreatePbuffer(d: *mut Display, c: GLXFBConfig, a: *const i32) -> GLXPbuffer {
    // SAFETY: inherits glXCreatePbuffer's attribute-list contract.
    unsafe { create(d, c, Kind::Pbuffer, 0, a, wire::X_GLXCreatePbuffer) }
}
pub(crate) unsafe fn CreateGLXPixmap(
    d: *mut Display,
    visual: *mut XVisualInfo,
    p: Pixmap,
) -> GLXPixmap {
    // SAFETY: legacy GLX supplies an initialized visual record.
    let Some(v) = (unsafe { visual.as_ref() }) else {
        return 0;
    };
    let Some(s) = Screen::get(d, v.screen) else {
        return 0;
    };
    let Some((_, c)) = s.legacy_visual(v.visualid) else {
        return 0;
    };
    // SAFETY: config was obtained from d, the legacy call supplies no attributes.
    unsafe {
        create(
            d,
            c.handle(),
            Kind::Pixmap,
            p,
            ptr::null(),
            wire::X_GLXCreateGLXPixmap,
        )
    }
}
fn destroy(d: *mut Display, id: XID, kind: Kind, op: u32, code: u32) {
    let removed = Screen::containing(d, id).and_then(|s| {
        let mut map = s.drawables.lock().unwrap();
        if map.0.get(&id).is_some_and(|v| v.kind == kind) {
            map.0.remove(&id)
        } else {
            None
        }
    });
    if removed.is_none() {
        error(d, op, code, true, id)
    }
}
pub(crate) unsafe fn DestroyWindow(d: *mut Display, id: GLXWindow) {
    destroy(
        d,
        id,
        Kind::Window,
        wire::X_GLXDestroyWindow,
        wire::GLXBadWindow,
    )
}
pub(crate) unsafe fn DestroyPixmap(d: *mut Display, id: GLXPixmap) {
    destroy(
        d,
        id,
        Kind::Pixmap,
        wire::X_GLXDestroyPixmap,
        wire::GLXBadPixmap,
    )
}
pub(crate) unsafe fn DestroyGLXPixmap(d: *mut Display, id: GLXPixmap) {
    destroy(
        d,
        id,
        Kind::Pixmap,
        wire::X_GLXDestroyGLXPixmap,
        wire::GLXBadPixmap,
    )
}
pub(crate) unsafe fn DestroyPbuffer(d: *mut Display, id: GLXPbuffer) {
    destroy(
        d,
        id,
        Kind::Pbuffer,
        wire::X_GLXDestroyPbuffer,
        wire::GLXBadPbuffer,
    )
}

fn find(dpy: *mut Display, id: XID, op: u32) -> Option<Arc<Surface>> {
    let result =
        Screen::containing(dpy, id).and_then(|s| s.drawables.lock().unwrap().0.get(&id).cloned());
    if result.is_none() {
        error(dpy, op, wire::GLXBadDrawable, true, id)
    }
    result
}
pub(crate) unsafe fn SwapBuffers(dpy: *mut Display, id: GLXDrawable) {
    if let Some(s) = find(dpy, id, wire::X_GLXSwapBuffers) {
        // SAFETY: surface remains alive throughout the EGL swap.
        if unsafe { e::eglSwapBuffers(s.display as _, s.handle as _) } == 0 {
            error(dpy, wire::X_GLXSwapBuffers, wire::GLXBadDrawable, true, id)
        }
    }
}
pub(crate) unsafe fn QueryDrawable(
    dpy: *mut Display,
    id: GLXDrawable,
    attribute: i32,
    out: *mut u32,
) {
    if let Some(s) = find(dpy, id, wire::X_GLXGetDrawableAttributes) {
        if let Some(value) = s.query(attribute as u32) {
            // SAFETY: GLX requires a writable unsigned integer.
            unsafe { out.write(value) }
        } else {
            error(
                dpy,
                wire::X_GLXGetDrawableAttributes,
                wire::BadValue,
                false,
                attribute as _,
            )
        }
    }
}
pub(crate) unsafe fn SelectEvent(dpy: *mut Display, id: GLXDrawable, mask: u64) {
    if let Some(s) = find(dpy, id, wire::X_GLXChangeDrawableAttributes) {
        if mask & !(x::PBUFFER_CLOBBER_MASK as u64) != 0 {
            error(
                dpy,
                wire::X_GLXChangeDrawableAttributes,
                wire::BadValue,
                false,
                mask,
            );
            return;
        }
        s.events.store(mask, Ordering::Relaxed)
    }
}
pub(crate) unsafe fn GetSelectedEvent(dpy: *mut Display, id: GLXDrawable, out: *mut u64) {
    if let Some(s) = find(dpy, id, wire::X_GLXGetDrawableAttributes) {
        // SAFETY: GLX requires one writable unsigned long.
        unsafe { out.write(s.events.load(Ordering::Relaxed)) }
    }
}
pub(crate) unsafe fn SwapIntervalEXT(dpy: *mut Display, id: GLXDrawable, interval: i32) {
    if let Some(s) = find(dpy, id, wire::X_GLXChangeDrawableAttributes) {
        if interval < 0 {
            error(
                dpy,
                wire::X_GLXChangeDrawableAttributes,
                wire::BadValue,
                false,
                interval as _,
            );
            return;
        }
        s.interval
            .store(interval.clamp(s.min, s.max), Ordering::Relaxed);
        if CURRENT.with_borrow(|b| {
            b.as_ref()
                .is_some_and(|g| g.display == dpy as usize && g.draw == id)
        }) {
            s.apply_interval()
        }
    }
}
