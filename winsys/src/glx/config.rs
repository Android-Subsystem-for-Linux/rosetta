use super::display::{Screen, X11};
use crate::api::{egl as e, glx as x, glx::types::*};
use std::{collections::BTreeMap, ptr};
use x11_dl::xlib;

#[derive(Clone)]
pub(super) struct Config {
    pub(super) native: usize,
    pub(super) id: i32,
    pub(super) visual: u64,
    pub(super) drawable: i32,
    pub(super) max_interval: i32,
    pub(super) min_interval: i32,
    attributes: BTreeMap<u32, i32>,
}

impl Config {
    pub(super) fn enumerate(
        dpy: *mut Display,
        screen: i32,
        display: e::types::EGLDisplay,
    ) -> Option<Box<[Self]>> {
        let mut n = 0;
        // SAFETY: the first call obtains the count, the second writes at most n EGLConfig values.
        let native = unsafe {
            if e::eglGetConfigs(display, ptr::null_mut(), 0, &mut n) == e::FALSE {
                return None;
            }
            let mut list = vec![ptr::null(); n as usize];
            if e::eglGetConfigs(display, list.as_mut_ptr(), n, &mut n) == e::FALSE {
                return None;
            }
            list.truncate(n as usize);
            list
        };
        let mut configs = Vec::new();
        for native in native {
            let Some(config) = Self::read(dpy, screen, display, native) else {
                continue;
            };
            configs.push(config);
        }
        for (i, c) in configs.iter_mut().enumerate() {
            c.id = (i + 1) as i32;
            c.attributes.insert(x::FBCONFIG_ID, c.id);
        }
        Some(configs.into_boxed_slice())
    }

    fn read(
        dpy: *mut Display,
        screen: i32,
        display: e::types::EGLDisplay,
        config: e::types::EGLConfig,
    ) -> Option<Self> {
        let get = |key: u32| {
            let mut value = 0;
            // SAFETY: the config belongs to this initialized display. Output is one EGLint.
            (unsafe { e::eglGetConfigAttrib(display, config, key as i32, &mut value) } == e::TRUE)
                .then_some(value)
        };
        if get(e::RENDERABLE_TYPE)? as u32 & e::OPENGL_ES3_BIT == 0 {
            return None;
        }
        let surface = get(e::SURFACE_TYPE)? as u32;
        let mut drawable = 0u32;
        for (native, public) in [
            (e::WINDOW_BIT, x::WINDOW_BIT),
            (e::PIXMAP_BIT, x::PIXMAP_BIT),
            (e::PBUFFER_BIT, x::PBUFFER_BIT),
        ] {
            if surface & native != 0 {
                drawable |= public;
            }
        }
        let visual = get(e::NATIVE_VISUAL_ID)? as u64;
        let class = if visual == 0 {
            x::NONE
        } else {
            let xlib = X11::get()?;
            let vis = xlib.visual(dpy, screen, visual);
            if vis.is_null() {
                return None;
            }
            // SAFETY: XGetVisualInfo returned an allocated record, which is freed after this read.
            let class = unsafe {
                let class = (*vis).class;
                (xlib.api.XFree)(vis.cast());
                class
            };
            match class {
                xlib::TrueColor => x::TRUE_COLOR,
                xlib::DirectColor => x::DIRECT_COLOR,
                xlib::PseudoColor => x::PSEUDO_COLOR,
                xlib::StaticColor => x::STATIC_COLOR,
                xlib::GrayScale => x::GRAY_SCALE,
                _ => x::STATIC_GRAY,
            }
        };
        let caveat = match get(e::CONFIG_CAVEAT)? as u32 {
            e::SLOW_CONFIG => x::SLOW_CONFIG,
            e::NON_CONFORMANT_CONFIG => x::NON_CONFORMANT_CONFIG,
            _ => x::NONE,
        };
        let id = get(e::CONFIG_ID)?;
        let mut a = BTreeMap::from([
            (x::USE_GL, 1),
            (x::RGBA, 1),
            (x::X_RENDERABLE, i32::from(visual != 0)),
            (x::X_VISUAL_TYPE, class as i32),
            (x::FBCONFIG_ID, id),
            (x::VISUAL_ID, visual as i32),
            (x::RENDER_TYPE, x::RGBA_BIT as i32),
            (x::DRAWABLE_TYPE, drawable as i32),
            (x::DOUBLEBUFFER, i32::from(drawable & x::WINDOW_BIT != 0)),
            (x::STEREO, 0),
            (x::LEVEL, 0),
            (x::AUX_BUFFERS, 0),
            (x::CONFIG_CAVEAT, caveat as i32),
            (x::SCREEN, screen),
            (x::ACCUM_RED_SIZE, 0),
            (x::ACCUM_GREEN_SIZE, 0),
            (x::ACCUM_BLUE_SIZE, 0),
            (x::ACCUM_ALPHA_SIZE, 0),
            (
                x::TRANSPARENT_TYPE,
                if get(e::TRANSPARENT_TYPE)? as u32 == e::TRANSPARENT_RGB {
                    x::TRANSPARENT_RGB
                } else {
                    x::NONE
                } as i32,
            ),
            (x::TRANSPARENT_ALPHA_VALUE, -1),
            (x::TRANSPARENT_INDEX_VALUE, -1),
        ]);
        for (key, backend) in [
            (x::RED_SIZE, e::RED_SIZE),
            (x::GREEN_SIZE, e::GREEN_SIZE),
            (x::BLUE_SIZE, e::BLUE_SIZE),
            (x::ALPHA_SIZE, e::ALPHA_SIZE),
            (x::DEPTH_SIZE, e::DEPTH_SIZE),
            (x::STENCIL_SIZE, e::STENCIL_SIZE),
            (x::SAMPLES, e::SAMPLES),
            (x::SAMPLE_BUFFERS, e::SAMPLE_BUFFERS),
            (x::MAX_PBUFFER_HEIGHT, e::MAX_PBUFFER_HEIGHT),
            (x::MAX_PBUFFER_WIDTH, e::MAX_PBUFFER_WIDTH),
            (x::MAX_PBUFFER_PIXELS, e::MAX_PBUFFER_PIXELS),
            (x::TRANSPARENT_RED_VALUE, e::TRANSPARENT_RED_VALUE),
            (x::TRANSPARENT_BLUE_VALUE, e::TRANSPARENT_BLUE_VALUE),
            (x::TRANSPARENT_GREEN_VALUE, e::TRANSPARENT_GREEN_VALUE),
        ] {
            a.insert(key, get(backend)?);
        }
        a.insert(
            x::BUFFER_SIZE,
            a[&x::RED_SIZE] + a[&x::GREEN_SIZE] + a[&x::BLUE_SIZE] + a[&x::ALPHA_SIZE],
        );
        Some(Self {
            native: config as usize,
            id,
            visual,
            drawable: drawable as i32,
            min_interval: get(e::MIN_SWAP_INTERVAL)?,
            max_interval: get(e::MAX_SWAP_INTERVAL)?,
            attributes: a,
        })
    }

    pub(super) fn handle(&self) -> GLXFBConfig {
        (self as *const Self).cast()
    }
    pub(super) fn get(&self, key: u32) -> Option<i32> {
        self.attributes.get(&key).copied()
    }

    fn fits(&self, wants: &BTreeMap<u32, i32>) -> bool {
        if let Some(&id) = wants.get(&x::FBCONFIG_ID)
            && id != -1
        {
            return self.id == id;
        }
        wants.iter().all(|(&key, &wanted)| {
            let Some(value) = self.get(key) else {
                return false;
            };
            if wanted == -1 {
                return true;
            }
            match key {
                x::RENDER_TYPE | x::DRAWABLE_TYPE => value & wanted == wanted,
                x::BUFFER_SIZE
                | x::RED_SIZE
                | x::GREEN_SIZE
                | x::BLUE_SIZE
                | x::ALPHA_SIZE
                | x::DEPTH_SIZE
                | x::STENCIL_SIZE
                | x::SAMPLES
                | x::SAMPLE_BUFFERS
                | x::AUX_BUFFERS
                | x::ACCUM_RED_SIZE
                | x::ACCUM_GREEN_SIZE
                | x::ACCUM_BLUE_SIZE
                | x::ACCUM_ALPHA_SIZE => value >= wanted,
                _ => value == wanted,
            }
        })
    }

    fn rank(&self, wants: &BTreeMap<u32, i32>) -> [i32; 10] {
        let a = &self.attributes;
        let color: i32 = [x::RED_SIZE, x::GREEN_SIZE, x::BLUE_SIZE, x::ALPHA_SIZE]
            .iter()
            .filter(|k| wants.get(k).copied().unwrap_or(0) > 0)
            .map(|k| a[k])
            .sum();
        [
            i32::from(a[&x::CONFIG_CAVEAT] != x::NONE as i32),
            a[&x::X_VISUAL_TYPE],
            -color,
            a[&x::BUFFER_SIZE],
            a[&x::DOUBLEBUFFER],
            a[&x::SAMPLE_BUFFERS],
            a[&x::SAMPLES],
            -a[&x::DEPTH_SIZE],
            a[&x::STENCIL_SIZE],
            self.id,
        ]
    }
}

impl Screen {
    pub(super) fn legacy_visual(&self, visual: u64) -> Option<(usize, &Config)> {
        self.configs
            .iter()
            .enumerate()
            .filter(|(_, c)| c.visual == visual && c.drawable as u32 & x::WINDOW_BIT != 0)
            .min_by_key(|(_, c)| {
                (
                    c.attributes[&x::SAMPLE_BUFFERS],
                    (c.attributes[&x::DEPTH_SIZE] - 24).abs(),
                    (c.attributes[&x::STENCIL_SIZE] - 8).abs(),
                    c.id,
                )
            })
    }
}

unsafe fn criteria(mut attrs: *const i32, legacy: bool) -> BTreeMap<u32, i32> {
    let mut a = BTreeMap::from([
        (x::DRAWABLE_TYPE, x::WINDOW_BIT as i32),
        (x::RENDER_TYPE, x::RGBA_BIT as i32),
        (x::LEVEL, 0),
        (x::STEREO, 0),
        (x::TRANSPARENT_TYPE, x::NONE as i32),
    ]);
    if legacy {
        a.insert(x::DOUBLEBUFFER, 0);
        a.insert(x::RGBA, 0);
    }
    if !attrs.is_null() {
        loop {
            // SAFETY: the GLX attribute list terminates with None; legacy booleans have no value.
            let key = unsafe { attrs.read() } as u32;
            if key == 0 {
                break;
            }
            // SAFETY: advance over the key and, for a value-bearing attribute, its integer value.
            unsafe {
                attrs = attrs.add(1);
                let value =
                    if legacy && matches!(key, x::USE_GL | x::RGBA | x::DOUBLEBUFFER | x::STEREO) {
                        1
                    } else {
                        let n = attrs.read();
                        attrs = attrs.add(1);
                        n
                    };
                a.insert(key, value);
            }
        }
    }
    a
}

unsafe fn config_array(configs: &[&Config], n: *mut i32) -> *mut GLXFBConfig {
    if n.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the caller provides a count. XFree releases Xlib-compatible malloc allocations.
    unsafe {
        *n = 0;
        if configs.is_empty() {
            return ptr::null_mut();
        }
        let list = libc::malloc(configs.len() * size_of::<GLXFBConfig>()).cast::<GLXFBConfig>();
        if list.is_null() {
            return list;
        }
        for (i, c) in configs.iter().enumerate() {
            list.add(i).write(c.handle());
        }
        *n = configs.len() as i32;
        list
    }
}

pub(crate) unsafe fn GetFBConfigs(dpy: *mut Display, screen: i32, n: *mut i32) -> *mut GLXFBConfig {
    let screen = Screen::get(dpy, screen);
    let configs: Vec<_> = screen.iter().flat_map(|s| s.configs.iter()).collect();
    // SAFETY: n is the GLX output parameter.
    unsafe { config_array(&configs, n) }
}
pub(crate) unsafe fn ChooseFBConfig(
    dpy: *mut Display,
    screen: i32,
    attrs: *const i32,
    n: *mut i32,
) -> *mut GLXFBConfig {
    // SAFETY: GLX 1.3 uses key/value pairs terminated by None.
    let wants = unsafe { criteria(attrs, false) };
    let screen = Screen::get(dpy, screen);
    let mut configs: Vec<_> = screen
        .iter()
        .flat_map(|s| s.configs.iter())
        .filter(|c| c.fits(&wants))
        .collect();
    configs.sort_by_key(|c| c.rank(&wants));
    // SAFETY: n is the GLX output parameter.
    unsafe { config_array(&configs, n) }
}
pub(crate) unsafe fn ChooseVisual(
    dpy: *mut Display,
    screen: i32,
    attrs: *mut i32,
) -> *mut XVisualInfo {
    // SAFETY: the GLX 1.0 list has legacy boolean syntax.
    let wants = unsafe { criteria(attrs, true) };
    let Some(s) = Screen::get(dpy, screen) else {
        return ptr::null_mut();
    };
    let c = s
        .configs
        .iter()
        .filter(|c| {
            c.visual != 0
                && c.fits(&wants)
                && s.legacy_visual(c.visual).is_some_and(|(_, v)| v.id == c.id)
        })
        .min_by_key(|c| c.rank(&wants));
    c.and_then(|c| X11::get().map(|x| x.visual(dpy, screen, c.visual)))
        .unwrap_or(ptr::null_mut())
}
pub(crate) unsafe fn GetVisualFromFBConfig(
    dpy: *mut Display,
    config: GLXFBConfig,
) -> *mut XVisualInfo {
    Screen::from_config(dpy, config)
        .and_then(|(s, i)| X11::get().map(|x| x.visual(dpy, s.number, s.configs[i].visual)))
        .unwrap_or(ptr::null_mut())
}
pub(crate) unsafe fn GetFBConfigAttrib(
    dpy: *mut Display,
    config: GLXFBConfig,
    key: i32,
    out: *mut i32,
) -> i32 {
    let Some((screen, i)) = Screen::from_config(dpy, config) else {
        return x::BAD_VISUAL as i32;
    };
    // SAFETY: caller provides one integer for the queried attribute.
    unsafe { attribute(&screen.configs[i], key, out) }
}
unsafe fn attribute(config: &Config, key: i32, out: *mut i32) -> i32 {
    let Some(value) = config.get(key as u32) else {
        return x::BAD_ATTRIBUTE as i32;
    };
    if out.is_null() {
        return x::BAD_VALUE as i32;
    }
    // SAFETY: non-null output retained the caller's write contract.
    unsafe { out.write(value) };
    0
}
pub(crate) unsafe fn GetConfig(
    dpy: *mut Display,
    visual: *mut XVisualInfo,
    key: i32,
    out: *mut i32,
) -> i32 {
    // SAFETY: GLX requires a live XVisualInfo for this display.
    let Some(vis) = (unsafe { visual.as_ref() }) else {
        return x::BAD_VISUAL as i32;
    };
    let Some(screen) = Screen::get(dpy, vis.screen) else {
        return x::BAD_SCREEN as i32;
    };
    let Some((_, c)) = screen.legacy_visual(vis.visualid) else {
        return x::BAD_VISUAL as i32;
    };
    // SAFETY: caller provides one integer.
    unsafe { attribute(c, key, out) }
}
