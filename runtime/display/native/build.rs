use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=ROSETTA_GFXSTREAM_LIB_DIR");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && env::var_os("CARGO_FEATURE_ANDROID_DISPLAY").is_some()
    {
        if let Some(lib_dir) = env::var_os("ROSETTA_GFXSTREAM_LIB_DIR") {
            println!(
                "cargo:rustc-link-search=native={}",
                PathBuf::from(lib_dir).display()
            );
            println!("cargo:rustc-link-lib=dylib=gfxstream_backend");
        }
        println!("cargo:rustc-link-lib=dylib=android");
        println!("cargo:rustc-link-lib=dylib=EGL");
        println!("cargo:rustc-link-lib=dylib=GLESv2");
        println!("cargo:rustc-link-lib=dylib=mediandk");

        #[cfg(feature = "android-display")]
        generate_android_bindings();
    }
}

#[cfg(feature = "android-display")]
fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(
        env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Android Bazel build")),
    )
}

#[cfg(feature = "android-display")]
fn android_bindgen(target_arg: &str, sysroot_arg: &str) -> bindgen::Builder {
    bindgen::Builder::default()
        .clang_arg(target_arg)
        .clang_arg(sysroot_arg)
        .layout_tests(false)
        .generate_comments(false)
}

#[cfg(feature = "android-display")]
fn generate_android_bindings() {
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("DISPLAY_ANDROID_API").expect("missing DISPLAY_ANDROID_API");
    println!("cargo:rerun-if-env-changed=DISPLAY_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    let out_dir = env_path("OUT_DIR");
    let target_arg = format!("--target=aarch64-linux-android{android_api}");
    let sysroot_arg = format!("--sysroot={}", sysroot.display());

    // 1. NDK API 29 ASurfaceControl / ASurfaceTransaction (uncovered by ndk-sys 0.6).
    android_bindgen(&target_arg, &sysroot_arg)
        .header_contents(
            "surface_control_wrapper.h",
            "#include <android/api-level.h>\n#include <android/surface_control.h>\n",
        )
        .raw_line("use ndk_sys::{AHardwareBuffer, ANativeWindow, ARect};")
        .blocklist_type("(AHardwareBuffer|ANativeWindow|ARect)")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "android_get_device_api_level\
            |ASurfaceControl_(create|createFromWindow|release)\
            |ASurfaceTransaction_(create|delete|apply|setOnComplete|reparent|setVisibility|setZOrder|setBuffer|setColor|setGeometry|setBufferTransparency|setBufferAlpha|setBufferDataSpace|setDamageRegion|setHdrMetadata_smpte2086|setHdrMetadata_cta861_3)\
            |ASurfaceTransactionStats_(getLatchTime|getPresentFenceFd|getASurfaceControls|releaseASurfaceControls|getPreviousReleaseFenceFd)",
        )
        .allowlist_type("ASurface.*")
        .allowlist_var("ASURFACE_TRANSACTION_.*")
        .generate()
        .expect("generate Android ASurfaceControl bindings")
        .write_to_file(out_dir.join("surface_control_sys.rs"))
        .expect("write OUT_DIR/surface_control_sys.rs");

    // 2. NDK API 29 EGL + GLES2 bindings.
    android_bindgen(&target_arg, &sysroot_arg)
        .header_contents(
            "egl_gles_wrapper.h",
            "#include <EGL/egl.h>\n#include <EGL/eglext.h>\n#include <GLES2/gl2.h>\n#include <GLES2/gl2ext.h>\n",
        )
        .raw_line("use ndk_sys::ANativeWindow;")
        .blocklist_type("ANativeWindow")
        .allowlist_function(
            "egl(GetDisplay|Initialize|QueryString|ChooseConfig|CreateContext|DestroyContext|CreateWindowSurface|CreatePbufferSurface|DestroySurface|MakeCurrent|SwapBuffers|SwapInterval|GetError|GetProcAddress)\
            |gl(GetString|Viewport|ClearColor|Clear|Enable|Disable|BlendFunc|CreateShader|ShaderSource|CompileShader|GetShaderiv|GetShaderInfoLog|DeleteShader|CreateProgram|AttachShader|LinkProgram|GetProgramiv|GetProgramInfoLog|DeleteProgram|UseProgram|GetUniformLocation|GetAttribLocation|Uniform1i|Uniform1f|Uniform4f|EnableVertexAttribArray|DisableVertexAttribArray|VertexAttribPointer|ActiveTexture|GenTextures|BindTexture|DeleteTextures|TexParameteri|DrawArrays|Flush|GenFramebuffers|BindFramebuffer|FramebufferTexture2D|CheckFramebufferStatus|DeleteFramebuffers)",
        )
        .allowlist_type(
            "EGL(Display|Config|Context|Surface|ImageKHR|SyncKHR|ClientBuffer|Boolean|int|NativeWindowType|NativeDisplayType)",
        )
        .allowlist_var(
            "EGL_(FALSE|TRUE|NONE|RED_SIZE|GREEN_SIZE|BLUE_SIZE|ALPHA_SIZE|SURFACE_TYPE|RENDERABLE_TYPE|PBUFFER_BIT|WINDOW_BIT|OPENGL_ES3_BIT|CONTEXT_CLIENT_VERSION|WIDTH|HEIGHT|EXTENSIONS|IMAGE_PRESERVED_KHR|NATIVE_BUFFER_ANDROID|SYNC_NATIVE_FENCE_ANDROID|SYNC_NATIVE_FENCE_FD_ANDROID)\
            |GL_(VENDOR|RENDERER|VERSION|COLOR_BUFFER_BIT|TRIANGLE_STRIP|FLOAT|BLEND|ONE|ONE_MINUS_SRC_ALPHA|TEXTURE0|TEXTURE_2D|TEXTURE_EXTERNAL_OES|TEXTURE_MAG_FILTER|TEXTURE_MIN_FILTER|TEXTURE_WRAP_S|TEXTURE_WRAP_T|LINEAR|CLAMP_TO_EDGE|VERTEX_SHADER|FRAGMENT_SHADER|COMPILE_STATUS|LINK_STATUS|FRAMEBUFFER|COLOR_ATTACHMENT0|FRAMEBUFFER_COMPLETE)",
        )
        .generate()
        .expect("generate Android EGL/GLES2 bindings")
        .write_to_file(out_dir.join("egl_gles_sys.rs"))
        .expect("write OUT_DIR/egl_gles_sys.rs");

    // 3. Internal C++ bridge header (bridge/android_window_bridge.h).
    let bridge_h = env_path("ANDROID_WINDOW_BRIDGE_H");
    println!("cargo:rerun-if-changed={}", bridge_h.display());
    android_bindgen(&target_arg, &sysroot_arg)
        .header(bridge_h.to_str().expect("UTF-8 ANDROID_WINDOW_BRIDGE_H"))
        .allowlist_function("rosetta_(gfxstream|adrenotools)_.*")
        .generate()
        .expect("generate android_window_bridge bindings")
        .write_to_file(out_dir.join("android_window_bridge_sys.rs"))
        .expect("write OUT_DIR/android_window_bridge_sys.rs");

    // 4. Upstream gfxstream stream_renderer C API headers.
    let gfxstream_marker = env_path("GFXSTREAM_MARKER");
    let gfxstream_include = gfxstream_marker
        .parent()
        .expect("GFXSTREAM_MARKER parent")
        .join("host/include");
    android_bindgen(&target_arg, &sysroot_arg)
        .header_contents(
            "stream_renderer_wrapper.h",
            "#include \"gfxstream/virtio-gpu-gfxstream-renderer-unstable.h\"\n",
        )
        .clang_arg(format!("-I{}", gfxstream_include.display()))
        .raw_line("use libc::iovec;")
        .blocklist_type("iovec")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .derive_default(true)
        .allowlist_function("stream_renderer_.*")
        .allowlist_type("stream_renderer_.*|RendererFlags")
        .allowlist_var("STREAM_RENDERER_.*|STREAM_HANDLE_TYPE_.*|STREAM_BLOB_.*")
        .generate()
        .expect("generate gfxstream stream_renderer bindings")
        .write_to_file(out_dir.join("stream_renderer_sys.rs"))
        .expect("write OUT_DIR/stream_renderer_sys.rs");
}
