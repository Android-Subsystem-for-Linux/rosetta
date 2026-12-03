use crate::egl;
use libloading::Library;
use std::{
    cell::Cell,
    ffi::{CStr, OsStr, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub struct Backend {
    pub f: egl::Functions,
    pub native_wayland: bool,
    _library: Library,
    gles: Library,
}

thread_local! {static ERROR: Cell<i32> = const { Cell::new(egl::SUCCESS as i32) };}
pub fn error(code: u32) {
    ERROR.set(code as i32);
}
pub fn take_error() -> i32 {
    ERROR.replace(egl::SUCCESS as i32)
}

pub fn get() -> Option<&'static Backend> {
    static INSTANCE: OnceLock<Result<Backend, String>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| Backend::open().inspect_err(|e| eprintln!("winsys EGL: {e}")))
        .as_ref()
        .ok()
}

pub fn library_path(name: &str) -> Result<PathBuf, String> {
    static DIRECTORY: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            let mut info = std::mem::MaybeUninit::uninit();
            // SAFETY: this function belongs to the platform DSO and dladdr fills one Dl_info.
            if unsafe { libc::dladdr(library_path as *const () as _, info.as_mut_ptr()) } == 0 {
                return Err("dladdr could not locate the EGL platform".into());
            }
            // SAFETY: the loader owns the NUL-terminated pathname.
            let path = unsafe { CStr::from_ptr(info.assume_init().dli_fname) };
            let path = Path::new(OsStr::from_bytes(path.to_bytes()))
                .canonicalize()
                .map_err(|e| e.to_string())?;
            path.parent()
                .map(Path::to_owned)
                .ok_or_else(|| "EGL platform has no library directory".into())
        })
        .as_ref()
        .map(|d| d.join(name))
        .map_err(Clone::clone)
}

impl Backend {
    fn provider(name: &str) -> Result<Library, String> {
        let path = library_path(name)?;
        // SAFETY: the packaged providers implement the Khronos ABI and are kept alive in
        // Backend. Resolve their internal calls locally: gfxstream's dummy surface calls
        // eglCreatePbufferSurface, also exported by the application-facing MobileGlues.
        unsafe {
            libloading::os::unix::Library::open(
                Some(&path),
                libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_DEEPBIND,
            )
        }
        .map(Into::into)
        .map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn gles_proc(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: the native GLES library outlives the untyped function pointer returned to EGL.
        unsafe {
            self.gles
                .get::<*mut c_void>(name.to_bytes_with_nul())
                .ok()
                .map(|p| *p)
        }
    }

    fn open() -> Result<Self, String> {
        let lib =
            Self::provider("backend-egl.so").or_else(|_| Self::provider("libEGL_emulation.so"))?;
        // The guest EGL initializer opens the GLES client itself. Bind that client's own
        // gl* calls before initialization can load it into the outer ELF symbol scope.
        let gles = Self::provider("libGLESv3_CM.so")
            .or_else(|_| Self::provider("libGLESv2_emulation.so"))?;
        // SAFETY: this is the named EGL function in the retained provider.
        let resolve = unsafe {
            lib.get::<unsafe extern "system" fn(*const i8) -> *mut c_void>(b"eglGetProcAddress\0")
        }
        .map_err(|e| e.to_string())?;
        let f = egl::Functions::load(|name| {
            // SAFETY: generated names are EGL commands and have static NUL-terminated storage.
            unsafe {
                lib.get::<*mut c_void>(name.to_bytes_with_nul())
                    .ok()
                    .map(|p| *p)
                    .or_else(|| {
                        std::ptr::NonNull::new(resolve(name.as_ptr().cast())).map(|p| p.as_ptr())
                    })
            }
        });
        let query = f.QueryString.ok_or("EGL backend lacks eglQueryString")?;
        // SAFETY: EGL_EXT_client_extensions defines a query with EGL_NO_DISPLAY.
        let ext = unsafe { query(std::ptr::null(), egl::EXTENSIONS as _) };
        // SAFETY: a non-null EGL string remains valid during this query.
        let native_wayland = !ext.is_null()
            && unsafe { CStr::from_ptr(ext) }
                .to_bytes()
                .split(|b| *b == b' ')
                .any(|e| matches!(e, b"EGL_KHR_platform_wayland" | b"EGL_EXT_platform_wayland"));
        if let Some(get_error) = f.GetError {
            // SAFETY: consume the error from the optional client-extension query on EGL 1.4.
            unsafe { get_error() };
        }
        Ok(Self {
            f,
            native_wayland,
            _library: lib,
            gles,
        })
    }
}
