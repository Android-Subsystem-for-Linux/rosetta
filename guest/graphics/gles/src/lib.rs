//! Thin Khronos `libGLESv2.so.2` proxy over `libGLESv2_emulation.so` that advertises
//! `GL_EXT_unpack_subimage` on OpenGL ES 3.0+ contexts (where `GL_UNPACK_ROW_LENGTH`,
//! `GL_UNPACK_SKIP_ROWS`, and `GL_UNPACK_SKIP_PIXELS` are already core and accepted by
//! gfxstream's GLES3 validator) so unmodified Linux Wayland compositors (`wlroots`/`labwc`,
//! `sway`, `weston`, `Xwayland`) run on hardware GLES without modifying read-only `gfxstream`.

#[allow(
    dead_code,
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    clippy::all,
    reason = "generated Khronos GLES 3.2 ABI and dispatch"
)]
mod gles {
    use std::ffi::c_void;
    type GLeglImageOES = *const c_void;
    include!(concat!(env!("OUT_DIR"), "/gles_dispatch.rs"));
}

#[cfg(target_os = "linux")]
use gles::types::{GLenum, GLint, GLubyte, GLuint};
#[cfg(target_os = "linux")]
use libloading::Library;
use std::ffi::{CStr, CString};
#[cfg(target_os = "linux")]
use std::{
    collections::HashMap,
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    sync::{LazyLock, Mutex, OnceLock},
};

const SYNTHESIZED_EXTS: &[&CStr] = &[c"GL_EXT_unpack_subimage", c"GL_OES_mapbuffer"];

fn is_gles3_version(version: &str) -> bool {
    version.starts_with("OpenGL ES 3.")
}

fn missing_synthesized_exts(raw_exts: &str) -> Vec<&'static CStr> {
    SYNTHESIZED_EXTS
        .iter()
        .copied()
        .filter(|ext| {
            let ext_str = ext.to_str().expect("static ASCII extension name");
            !raw_exts.split_ascii_whitespace().any(|tok| tok == ext_str)
        })
        .collect()
}

fn augment_extensions(raw_exts: &str) -> Option<Box<CStr>> {
    let missing = missing_synthesized_exts(raw_exts);
    if missing.is_empty() {
        return None;
    }
    let mut merged = raw_exts.to_owned();
    for ext in missing {
        if !merged.is_empty() && !merged.ends_with(' ') {
            merged.push(' ');
        }
        merged.push_str(ext.to_str().expect("static ASCII extension name"));
    }
    Some(
        CString::new(merged)
            .expect("GL extension names contain no interior NUL")
            .into_boxed_c_str(),
    )
}

#[cfg(target_os = "linux")]
pub(crate) struct Backend {
    pub f: gles::Functions,
    _library: Library,
}

#[cfg(target_os = "linux")]
fn sibling_dir() -> Result<PathBuf, String> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: `sibling_dir` lives inside `libasl-gles.so`; `dladdr` fills one `Dl_info`.
    if unsafe { libc::dladdr(sibling_dir as *const () as _, info.as_mut_ptr()) } == 0 {
        return Err("dladdr could not locate libasl-gles.so".into());
    }
    // SAFETY: the loader owns the NUL-terminated pathname in `dli_fname`.
    let path = unsafe { CStr::from_ptr(info.assume_init().dli_fname) };
    let path = Path::new(OsStr::from_bytes(path.to_bytes()))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    path.parent()
        .map(Path::to_owned)
        .ok_or_else(|| "libasl-gles.so has no parent directory".into())
}

#[cfg(target_os = "linux")]
fn ensure_gfxstream_env(dir: &Path) -> Result<(), String> {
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

#[cfg(target_os = "linux")]
pub(crate) fn backend() -> Option<&'static Backend> {
    static INSTANCE: OnceLock<Result<Backend, String>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let dir = sibling_dir()?;
            ensure_gfxstream_env(&dir)?;
            let path = dir.join("libGLESv2_emulation.so");
            // SAFETY: `libGLESv2_emulation.so` is the packaged gfxstream GLES library kept
            // alive inside `INSTANCE`. `RTLD_LOCAL` shares the link_map with `libEGL_emulation.so`.
            let lib: Library = unsafe {
                libloading::os::unix::Library::open(Some(&path), libc::RTLD_NOW | libc::RTLD_LOCAL)
            }
            .map(Into::into)
            .map_err(|e| format!("{}: {e}", path.display()))?;
            let f = gles::Functions::load(|name| {
                // SAFETY: `name` is a static NUL-terminated GL symbol name.
                unsafe {
                    lib.get::<*mut std::ffi::c_void>(name.to_bytes_with_nul())
                        .ok()
                        .map(|p| *p)
                }
            });
            Ok(Backend { f, _library: lib })
        })
        .as_ref()
        .inspect_err(|e| eprintln!("asl-gles: {e}"))
        .ok()
}

#[cfg(target_os = "linux")]
fn current_context_is_gles3(b: &Backend) -> bool {
    let Some(get_str) = b.f.GetString else {
        return false;
    };
    // SAFETY: querying `GL_VERSION` returns either null or a static NUL-terminated string.
    let ptr = unsafe { get_str(gles::VERSION) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: non-null GL string is NUL-terminated.
    let ver = unsafe { CStr::from_ptr(ptr.cast()) }.to_string_lossy();
    is_gles3_version(&ver)
}

#[cfg(target_os = "linux")]
fn missing_for_current_context(b: &Backend) -> Vec<&'static CStr> {
    if !current_context_is_gles3(b) {
        return Vec::new();
    }
    let Some(get_str) = b.f.GetString else {
        return Vec::new();
    };
    // SAFETY: querying `GL_EXTENSIONS` returns either null or a NUL-terminated string.
    let ptr = unsafe { get_str(gles::EXTENSIONS) };
    if ptr.is_null() {
        return Vec::new();
    }
    // SAFETY: non-null GL string is NUL-terminated.
    let raw = unsafe { CStr::from_ptr(ptr.cast()) }.to_string_lossy();
    missing_synthesized_exts(&raw)
}

#[cfg(target_os = "linux")]
static EXT_CACHE: LazyLock<Mutex<HashMap<usize, Box<CStr>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(target_os = "linux")]
#[allow(non_snake_case, reason = "matches generated GL command name")]
pub(crate) unsafe fn override_GetString(name: GLenum) -> *const GLubyte {
    let Some(b) = backend() else {
        return ptr::null();
    };
    let Some(get_str) = b.f.GetString else {
        return ptr::null();
    };
    // SAFETY: forwards caller's GLenum to `libGLESv2_emulation.so`.
    let raw = unsafe { get_str(name) };
    if name != gles::EXTENSIONS || raw.is_null() || !current_context_is_gles3(b) {
        return raw;
    }
    let key = raw as usize;
    let mut cache = EXT_CACHE.lock().unwrap();
    if let Some(cached) = cache.get(&key) {
        return cached.as_ptr().cast();
    }
    // SAFETY: `raw` is a non-null NUL-terminated GL extension string.
    let raw_str = unsafe { CStr::from_ptr(raw.cast()) }.to_string_lossy();
    let Some(augmented) = augment_extensions(&raw_str) else {
        return raw;
    };
    let out = augmented.as_ptr().cast();
    cache.insert(key, augmented);
    out
}

#[cfg(target_os = "linux")]
#[allow(non_snake_case, reason = "matches generated GL command name")]
pub(crate) unsafe fn override_GetIntegerv(pname: GLenum, data: *mut GLint) {
    let Some(b) = backend() else {
        return;
    };
    let Some(get_int) = b.f.GetIntegerv else {
        return;
    };
    // SAFETY: forwards caller's GLenum and output pointer to `libGLESv2_emulation.so`.
    unsafe { get_int(pname, data) };
    if pname == gles::NUM_EXTENSIONS && !data.is_null() {
        let extra = missing_for_current_context(b).len() as GLint;
        if extra > 0 {
            // SAFETY: `data` was written by `glGetIntegerv(GL_NUM_EXTENSIONS)` above.
            unsafe { *data += extra };
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(non_snake_case, reason = "matches generated GL command name")]
pub(crate) unsafe fn override_GetStringi(name: GLenum, index: GLuint) -> *const GLubyte {
    let Some(b) = backend() else {
        return ptr::null();
    };
    let Some(get_stri) = b.f.GetStringi else {
        return ptr::null();
    };
    if name == gles::EXTENSIONS
        && let Some(get_int) = b.f.GetIntegerv
    {
        let mut base_count: GLint = 0;
        // SAFETY: stack local `base_count` receives `GL_NUM_EXTENSIONS`.
        unsafe { get_int(gles::NUM_EXTENSIONS, &mut base_count) };
        if base_count >= 0 && index >= base_count as GLuint {
            let missing = missing_for_current_context(b);
            if let Some(ext) = missing.get((index - base_count as GLuint) as usize) {
                return ext.as_ptr().cast();
            }
        }
    }
    // SAFETY: forwards caller's query to `libGLESv2_emulation.so`.
    unsafe { get_stri(name, index) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesizes_gles3_core_extensions_only_when_missing() {
        assert!(is_gles3_version("OpenGL ES 3.1 (OpenGL ES 3.2 Adreno)"));
        assert!(!is_gles3_version("OpenGL ES 2.0"));

        let added = augment_extensions("GL_OES_EGL_image GL_EXT_texture_format_BGRA8888")
            .expect("must append missing extensions");
        assert_eq!(
            added.to_str().unwrap(),
            "GL_OES_EGL_image GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage GL_OES_mapbuffer"
        );
        assert!(
            augment_extensions("GL_OES_EGL_image GL_EXT_unpack_subimage GL_OES_mapbuffer")
                .is_none()
        );
    }
}
