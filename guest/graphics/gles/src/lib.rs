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

const SYNTHESIZED_EXT: &str = "GL_EXT_unpack_subimage";
#[cfg(target_os = "linux")]
const SYNTHESIZED_EXT_C: &CStr = c"GL_EXT_unpack_subimage";

fn is_gles3_version(version: &str) -> bool {
    version.starts_with("OpenGL ES 3.")
}

fn needs_synthesized_ext(raw_exts: &str) -> bool {
    !raw_exts
        .split_ascii_whitespace()
        .any(|tok| tok == SYNTHESIZED_EXT)
}

fn augment_extensions(raw_exts: &str) -> Option<Box<CStr>> {
    if !needs_synthesized_ext(raw_exts) {
        return None;
    }
    let mut merged = raw_exts.to_owned();
    if !merged.is_empty() && !merged.ends_with(' ') {
        merged.push(' ');
    }
    merged.push_str(SYNTHESIZED_EXT);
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
fn needs_for_current_context(b: &Backend) -> bool {
    if !current_context_is_gles3(b) {
        return false;
    }
    let Some(get_str) = b.f.GetString else {
        return false;
    };
    // SAFETY: querying `GL_EXTENSIONS` returns either null or a NUL-terminated string.
    let ptr = unsafe { get_str(gles::EXTENSIONS) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: non-null GL string is NUL-terminated.
    let raw = unsafe { CStr::from_ptr(ptr.cast()) }.to_string_lossy();
    needs_synthesized_ext(&raw)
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
        if needs_for_current_context(b) {
            // SAFETY: `data` was written by `glGetIntegerv(GL_NUM_EXTENSIONS)` above.
            unsafe { *data += 1 };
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
        if base_count >= 0 && index == base_count as GLuint && needs_for_current_context(b) {
            return SYNTHESIZED_EXT_C.as_ptr().cast();
        }
    }
    // SAFETY: forwards caller's query to `libGLESv2_emulation.so`.
    unsafe { get_stri(name, index) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesizes_unpack_subimage_on_gles3_only_when_missing() {
        assert!(is_gles3_version("OpenGL ES 3.1 (OpenGL ES 3.2 Adreno)"));
        assert!(!is_gles3_version("OpenGL ES 2.0"));

        let added = augment_extensions("GL_OES_EGL_image GL_EXT_texture_format_BGRA8888")
            .expect("must append missing extension");
        assert_eq!(
            added.to_str().unwrap(),
            "GL_OES_EGL_image GL_EXT_texture_format_BGRA8888 GL_EXT_unpack_subimage"
        );
        assert!(augment_extensions("GL_OES_EGL_image GL_EXT_unpack_subimage").is_none());
    }
}
