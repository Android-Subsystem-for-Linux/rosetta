use crate::egl;
use libloading::Library;
use std::{
    cell::Cell,
    ffi::{CStr, CString, OsStr, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub struct Backend {
    pub f: egl::Functions,
    _library: Library,
    _gles_raw: Library,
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
        .get_or_init(|| Backend::open().inspect_err(|e| eprintln!("asl-egl: {e}")))
        .as_ref()
        .ok()
}

fn library_dir() -> Result<&'static Path, String> {
    static DIRECTORY: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            let mut info = std::mem::MaybeUninit::uninit();
            // SAFETY: this function belongs to libasl-egl.so and dladdr fills one Dl_info.
            if unsafe { libc::dladdr(library_dir as *const () as _, info.as_mut_ptr()) } == 0 {
                return Err("dladdr could not locate libasl-egl.so".into());
            }
            // SAFETY: the loader owns the NUL-terminated pathname.
            let path = unsafe { CStr::from_ptr(info.assume_init().dli_fname) };
            let path = Path::new(OsStr::from_bytes(path.to_bytes()))
                .canonicalize()
                .map_err(|e| e.to_string())?;
            path.parent()
                .map(Path::to_owned)
                .ok_or_else(|| "libasl-egl.so has no library directory".into())
        })
        .as_deref()
        .map_err(Clone::clone)
}

pub(crate) fn library_path(name: &str) -> Result<PathBuf, String> {
    Ok(library_dir()?.join(name))
}

/// Ensures gfxstream guest GLES defaults (`GFXSTREAM_TRANSPORT` and `GFXSTREAM_TESTDATA_PATH`)
/// are populated relative to `$ORIGIN` when not explicitly overridden by the caller.
fn ensure_gfxstream_env() -> Result<(), String> {
    let dir = library_dir()?;
    let dir_c = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| "library directory contains interior NUL")?;
    // SAFETY: NUL-terminated C strings passed to `setenv(..., 0)` (no overwrite).
    unsafe {
        libc::setenv(
            c"GFXSTREAM_TRANSPORT".as_ptr(),
            c"virtio-gpu-pipe".as_ptr(),
            0,
        );
        libc::setenv(c"GFXSTREAM_TESTDATA_PATH".as_ptr(), dir_c.as_ptr(), 0);
    }
    Ok(())
}

extern "C" fn init_gfxstream_env() {
    let _ = ensure_gfxstream_env();
}

#[used]
#[unsafe(link_section = ".init_array")]
static INIT_GFXSTREAM_ENV: extern "C" fn() = init_gfxstream_env;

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
        ensure_gfxstream_env()?;
        let lib = Self::provider("libEGL_emulation.so")?;
        // The guest EGL initializer opens the GLES client itself. Bind that client's own
        // gl* calls before initialization can load it into the outer ELF symbol scope.
        let gles_raw = Self::provider("libGLESv2_emulation.so")?;
        // Open `libasl-gles.so` so `eglGetProcAddress` sees synthesized GLES 3.0+ extensions
        // (`GL_EXT_unpack_subimage`) consistently with `libGLESv2.so.2`.
        let gles_path = library_path("libasl-gles.so")?;
        // SAFETY: `libasl-gles.so` is the packaged GLES proxy kept alive in `Backend`.
        let gles: Library = unsafe {
            libloading::os::unix::Library::open(Some(&gles_path), libc::RTLD_NOW | libc::RTLD_LOCAL)
        }
        .map(Into::into)
        .map_err(|e| format!("{}: {e}", gles_path.display()))?;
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
                        std::ptr::NonNull::new(resolve(name.as_ptr().cast()))
                            .map(std::ptr::NonNull::as_ptr)
                    })
            }
        });
        Ok(Self {
            f,
            _library: lib,
            _gles_raw: gles_raw,
            gles,
        })
    }
}
