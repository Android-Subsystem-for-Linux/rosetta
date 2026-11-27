use super::{config::Config, drawable::Drawables};
use crate::api::{egl as e, glx::types::*};
use std::{
    collections::HashMap,
    ptr,
    sync::{Arc, LazyLock, Mutex, OnceLock},
};
use x11_dl::{xlib, xlib_xcb};

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    dead_code,
    clippy::upper_case_acronyms,
    reason = "bindgen preserves Xlib's Display layout and X11 protocol type and constant names"
)]
pub(super) mod wire {
    include!(concat!(env!("OUT_DIR"), "/x11_abi.rs"));
}

pub(super) struct X11 {
    pub(super) api: xlib::Xlib,
    xcb: xlib_xcb::Xlib_xcb,
}

impl X11 {
    pub(super) fn get() -> Option<&'static Self> {
        static X11_LIB: OnceLock<Option<X11>> = OnceLock::new();
        X11_LIB
            .get_or_init(|| {
                let api = xlib::Xlib::open().ok()?;
                Some(Self {
                    api,
                    xcb: xlib_xcb::Xlib_xcb::open().ok()?,
                })
            })
            .as_ref()
    }

    pub(super) fn id(&self, dpy: *mut Display) -> Option<XID> {
        // SAFETY: Xlib owns this live XCB connection. The thread-safe XCB allocator
        // allocates from the same XID space as the application's Xlib requests.
        let id = unsafe {
            let connection = (self.xcb.XGetXCBConnection)(dpy.cast());
            wire::xcb_generate_id(connection.cast())
        };
        (id != u32::MAX).then_some(id.into())
    }

    pub(super) fn visual(&self, dpy: *mut Display, screen: i32, id: u64) -> *mut XVisualInfo {
        if id == 0 {
            return ptr::null_mut();
        }
        // SAFETY: the mask selects exactly the initialized fields of the template.
        // XGetVisualInfo returns an array which the GLX caller releases with XFree.
        unsafe {
            let mut template: xlib::XVisualInfo = std::mem::zeroed();
            template.visualid = id;
            template.screen = screen;
            let mut count = 0;
            (self.api.XGetVisualInfo)(
                dpy.cast(),
                xlib::VisualScreenMask | xlib::VisualIDMask,
                &mut template,
                &mut count,
            )
            .cast()
        }
    }

    fn install_close_callback(&self, dpy: *mut Display) -> bool {
        // SAFETY: the extension slot is private to winsys on this live Display.
        unsafe {
            let slot = (self.api.XAddExtension)(dpy.cast());
            if slot.is_null() {
                return false;
            }
            (self.api.XESetCloseDisplay)(dpy.cast(), (*slot).extension, Some(close_display));
        }
        true
    }
}

unsafe extern "C" fn close_display(dpy: *mut xlib::Display, _codes: *mut xlib::XExtCodes) -> i32 {
    super::CONTEXTS
        .lock()
        .unwrap()
        .retain(|_, c| c.screen.display != dpy as usize);
    let screens: Vec<_> = {
        let mut screens = SCREENS.lock().unwrap();
        screens
            .extract_if(|(display, _), _| *display == dpy as usize)
            .map(|(_, screen)| screen)
            .collect()
    };
    for screen in screens {
        screen.close()
    }
    0
}

/// Raise an extension error through Xlib's usual application error handler.
pub(super) fn error(dpy: *mut Display, minor: u32, code: u32, extension: bool, resource: u64) {
    let Some(x) = X11::get() else { return };
    if dpy.is_null() {
        return;
    }
    let (mut major, mut event, mut base) = (0, 0, 0);
    // SAFETY: called without driver locks because the X error handler may re-enter GLX.
    unsafe {
        if (x.api.XQueryExtension)(
            dpy.cast(),
            c"GLX".as_ptr(),
            &mut major,
            &mut event,
            &mut base,
        ) == 0
        {
            return;
        }
        let display = dpy.cast::<wire::_XDisplay>();
        // _XError releases and reacquires the extension's internal Display lock
        // around the application callback. XLockDisplay manages a separate user lock.
        let locks = (*display).lock_fns.as_ref();
        if let Some(fns) = locks {
            fns.lock_display.expect("Xlib display lock")(display);
        }
        let mut event: wire::xError = std::mem::zeroed();
        event.type_ = wire::X_Error as _;
        event.errorCode = (code as i32 + if extension { base } else { 0 }) as _;
        event.sequenceNumber = (*display).request as _;
        event.resourceID = resource as _;
        event.majorCode = major as _;
        event.minorCode = minor as _;
        wire::_XError(display, &mut event);
        if let Some(fns) = locks {
            fns.unlock_display.expect("Xlib display unlock")(display);
        }
    }
}

pub(super) struct Screen {
    pub(super) display: usize,
    pub(super) number: i32,
    pub(super) egl: usize,
    pub(super) configs: Box<[Config]>,
    pub(super) drawables: Mutex<Drawables>,
}

type Screens = HashMap<(usize, i32), Arc<Screen>>;
static SCREENS: LazyLock<Mutex<Screens>> = LazyLock::new(|| Mutex::new(HashMap::new()));

impl Screen {
    pub(super) fn get(dpy: *mut Display, number: i32) -> Option<Arc<Self>> {
        let x = X11::get()?;
        // SAFETY: non-null display passed to GLX is an open Xlib connection.
        if dpy.is_null() || number < 0 || number >= unsafe { (x.api.XScreenCount)(dpy.cast()) } {
            return None;
        }
        let key = (dpy as usize, number);
        let mut screens = SCREENS.lock().unwrap();
        if let Some(s) = screens.get(&key) {
            return Some(Arc::clone(s));
        }
        let first = !screens.keys().any(|(d, _)| *d == key.0);
        if first && !x.install_close_callback(dpy) {
            return None;
        }
        let attrs = [
            e::PLATFORM_X11_SCREEN_KHR as isize,
            number as isize,
            e::NONE as isize,
        ];
        // SAFETY: X11 platform takes a Display pointer, a screen number and an EGL_NONE terminator.
        let display =
            unsafe { e::eglGetPlatformDisplay(e::PLATFORM_X11_KHR, dpy.cast(), attrs.as_ptr()) };
        if display.is_null() {
            return None;
        }
        // SAFETY: initialized display is retained by this screen until XCloseDisplay.
        if unsafe { e::eglInitialize(display, ptr::null_mut(), ptr::null_mut()) } == e::FALSE {
            return None;
        }
        let configs = Config::enumerate(dpy, number, display)?;
        let s = Arc::new(Self {
            display: dpy as usize,
            number,
            egl: display as usize,
            configs,
            drawables: Mutex::default(),
        });
        screens.insert(key, Arc::clone(&s));
        Some(s)
    }

    pub(super) fn from_config(
        dpy: *mut Display,
        config: GLXFBConfig,
    ) -> Option<(Arc<Self>, usize)> {
        let screens = SCREENS.lock().unwrap();
        screens
            .iter()
            .filter(|((d, _), _)| *d == dpy as usize)
            .find_map(|(_, s)| {
                s.configs
                    .iter()
                    .position(|c| c.handle() == config)
                    .map(|index| (Arc::clone(s), index))
            })
    }

    pub(super) fn containing(dpy: *mut Display, id: GLXDrawable) -> Option<Arc<Self>> {
        let screens = SCREENS.lock().unwrap();
        screens
            .iter()
            .filter(|((d, _), _)| *d == dpy as usize)
            .find_map(|(_, screen)| {
                screen
                    .drawables
                    .lock()
                    .unwrap()
                    .contains(id)
                    .then(|| Arc::clone(screen))
            })
    }

    fn close(&self) {
        self.drawables.lock().unwrap().clear(self);
        // SAFETY: called by Xlib's close hook while the native connection is still present.
        unsafe { e::eglTerminate(self.egl as _) };
    }
}
