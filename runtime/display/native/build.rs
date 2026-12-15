use std::{env, path::Path, path::PathBuf};

fn resolve_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        env::current_dir().expect("cwd").join(p)
    }
}

fn main() {
    compile_agent_proto();
    generate_libyuv_bindings();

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

fn compile_agent_proto() {
    let manifest_dir = resolve_path(PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    ));
    let workspace = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.clone());
    let proto_root = resolve_path(
        env::var_os("ROSETTA_PROTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("contracts/proto")),
    );
    let agent_proto = resolve_path(
        env::var_os("ROSETTA_AGENT_PROTO")
            .map(PathBuf::from)
            .unwrap_or_else(|| proto_root.join("rosetta/display/agent.proto")),
    );
    println!("cargo:rerun-if-changed={}", agent_proto.display());
    println!("cargo:rerun-if-env-changed=PROTOC");
    println!("cargo:rerun-if-env-changed=ROSETTA_PROTO_ROOT");
    println!("cargo:rerun-if-env-changed=ROSETTA_AGENT_PROTO");

    let mut cfg = prost_build::Config::new();
    if let Some(protoc) = env::var_os("PROTOC") {
        cfg.protoc_executable(resolve_path(PathBuf::from(protoc)));
    }
    cfg.compile_protos(&[agent_proto], &[proto_root])
        .expect("compile rosetta/display/agent.proto");
}

fn env_path(key: &str) -> PathBuf {
    println!("cargo:rerun-if-env-changed={key}");
    PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("missing {key} from the Bazel build")))
}

fn ndk_target_and_sysroot() -> (String, String) {
    let clang = env_path("CLANG_PATH");
    let android_api = env::var("DISPLAY_ANDROID_API").expect("missing DISPLAY_ANDROID_API");
    println!("cargo:rerun-if-env-changed=DISPLAY_ANDROID_API");
    let sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .unwrap_or_else(|| panic!("invalid CLANG_PATH: {}", clang.display()));
    (
        format!("--target=aarch64-linux-android{android_api}"),
        format!("--sysroot={}", sysroot.display()),
    )
}

fn android_bindgen(target_arg: &str, sysroot_arg: &str) -> bindgen::Builder {
    bindgen::Builder::default()
        .clang_arg(target_arg)
        .clang_arg(sysroot_arg)
        .layout_tests(false)
        .generate_comments(false)
}

fn generate_libyuv_bindings() {
    let (target_arg, sysroot_arg) = ndk_target_and_sysroot();
    let out_dir = env_path("OUT_DIR");
    let libyuv_marker = env_path("LIBYUV_MARKER");
    let libyuv_include = libyuv_marker
        .parent()
        .expect("LIBYUV_MARKER parent")
        .join("include");
    android_bindgen(&target_arg, &sysroot_arg)
        .header_contents(
            "libyuv_wrapper.h",
            "#include \"libyuv/convert.h\"\n#include \"libyuv/convert_from.h\"\n#include \"libyuv/convert_from_argb.h\"\n#include \"libyuv/planar_functions.h\"\n",
        )
        .clang_arg(format!("-I{}", libyuv_include.display()))
        .allowlist_function(
            "ARGBToABGR|Android420ToI420|I420ToNV12|MergeUVPlane|NV12Copy|NV12ToNV21",
        )
        .generate()
        .expect("generate libyuv bindings")
        .write_to_file(out_dir.join("libyuv_sys.rs"))
        .expect("write OUT_DIR/libyuv_sys.rs");
}

#[cfg(feature = "android-display")]
fn generate_android_bindings() {
    let (target_arg, sysroot_arg) = ndk_target_and_sysroot();
    let out_dir = env_path("OUT_DIR");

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
        .allowlist_type("RosettaExternalAhb.*")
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
