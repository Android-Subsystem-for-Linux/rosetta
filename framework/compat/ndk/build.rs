use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    println!("cargo:rustc-link-lib=dylib=android");
    println!("cargo:rustc-link-lib=dylib=EGL");
    println!("cargo:rustc-link-lib=dylib=GLESv2");

    // 1. NDK API 29 ASurfaceControl / ASurfaceTransaction (uncovered by ndk-sys 0.6).
    let sc_builder = rust_build_support::android_ndk_bindgen("NDK_COMPAT_ANDROID_API")
        .header_contents(
            "surface_control_wrapper.h",
            "#include <android/surface_control.h>\n",
        )
        .raw_line("use ndk_sys::{AHardwareBuffer, ANativeWindow, ARect};")
        .blocklist_type("(AHardwareBuffer|ANativeWindow|ARect)")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "ASurfaceControl_(create|createFromWindow|release)\
            |ASurfaceTransaction_(create|delete|apply|setOnComplete|reparent|setVisibility|setZOrder|setBuffer|setGeometry|setBufferTransparency|setBufferAlpha|setBufferDataSpace|setDamageRegion)\
            |ASurfaceTransactionStats_(getLatchTime|getPresentFenceFd|getASurfaceControls|releaseASurfaceControls|getPreviousReleaseFenceFd)",
        )
        .allowlist_type("ASurface.*")
        .allowlist_var("ASURFACE_TRANSACTION_.*");
    rust_build_support::write_bindings(
        sc_builder,
        "surface_control_sys.rs",
        "Android ASurfaceControl",
    );

    // 2. NDK API 31+ ASurfaceTransaction dynamic-symbol typedefs & constants (zero static imports).
    let sc_ext_builder = rust_build_support::android_ndk_bindgen_api("31")
        .header_contents(
            "surface_control_ext_wrapper.h",
            "#include <android/native_window.h>\n\
             #include <android/surface_control.h>\n\
             typedef typeof(ASurfaceTransaction_setCrop) *AslSetCropFn;\n\
             typedef typeof(ASurfaceTransaction_setOnCommit) *AslSetOnCommitFn;\n\
             typedef typeof(ASurfaceTransaction_setFrameRate) *AslSetFrameRateFn;\n\
             typedef typeof(ASurfaceTransaction_setFrameRateWithChangeStrategy) *AslSetFrameRateWithStrategyFn;\n\
             static const int8_t ASL_FRAME_RATE_COMPATIBILITY_DEFAULT = ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_DEFAULT;\n\
             static const int8_t ASL_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS = ANATIVEWINDOW_CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS;\n",
        )
        .raw_line("use ndk_sys::ARect;")
        .raw_line("use super::sys::{ASurfaceControl, ASurfaceTransaction, ASurfaceTransactionStats};")
        .blocklist_type("(ARect|ASurfaceControl|ASurfaceTransaction|ASurfaceTransactionStats)")
        .allowlist_type("AslSet(Crop|OnCommit|FrameRate|FrameRateWithStrategy)Fn|ASurfaceTransaction_OnCommit")
        .allowlist_var("ASL_(FRAME_RATE_COMPATIBILITY_DEFAULT|CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS)");
    rust_build_support::write_bindings(
        sc_ext_builder,
        "surface_control_ext_sys.rs",
        "Android ASurfaceControl API 31+ typedefs",
    );

    // 3. NDK API 36 ADPF dynamic-symbol typedefs (zero static imports).
    let adpf_builder = rust_build_support::android_ndk_bindgen_api("36")
        .header_contents(
            "adpf_wrapper.h",
            "#include <android/performance_hint.h>\n\
             typedef typeof(APerformanceHint_getManager) *AslAdpfGetManagerFn;\n\
             typedef typeof(APerformanceHint_createSession) *AslAdpfCreateSessionFn;\n\
             typedef typeof(APerformanceHint_getPreferredUpdateRateNanos) *AslAdpfGetPreferredRateFn;\n\
             typedef typeof(APerformanceHint_updateTargetWorkDuration) *AslAdpfUpdateTargetFn;\n\
             typedef typeof(APerformanceHint_reportActualWorkDuration) *AslAdpfReportActualFn;\n\
             typedef typeof(APerformanceHint_closeSession) *AslAdpfCloseSessionFn;\n\
             typedef typeof(APerformanceHint_setThreads) *AslAdpfSetThreadsFn;\n\
             typedef typeof(APerformanceHint_notifyWorkloadIncrease) *AslAdpfNotifyWorkloadIncreaseFn;\n",
        )
        .allowlist_type("APerformanceHint(Manager|Session)|AslAdpf.*Fn");
    rust_build_support::write_bindings(adpf_builder, "adpf_sys.rs", "Android ADPF API 36 typedefs");

    // 4. Linux kernel <linux/sync_file.h> ioctl structs and command constants.
    let sync_file_builder = rust_build_support::android_ndk_bindgen("NDK_COMPAT_ANDROID_API")
        .header_contents(
            "sync_file_wrapper.h",
            "#include <linux/sync_file.h>\n\
             static const unsigned long ASL_SYNC_IOC_MERGE = SYNC_IOC_MERGE;\n\
             static const unsigned long ASL_SYNC_IOC_FILE_INFO = SYNC_IOC_FILE_INFO;\n",
        )
        .derive_default(true)
        .allowlist_type("sync_file_info|sync_merge_data")
        .allowlist_var("ASL_SYNC_IOC_(MERGE|FILE_INFO)");
    rust_build_support::write_bindings(
        sync_file_builder,
        "sync_file_sys.rs",
        "Linux sync_file UAPI",
    );

    // 5. NDK API 29 EGL + GLES2 bindings.
    let egl_builder = rust_build_support::android_ndk_bindgen("NDK_COMPAT_ANDROID_API")
        .header_contents(
            "egl_gles_wrapper.h",
            "#include <EGL/egl.h>\n#include <EGL/eglext.h>\n#include <GLES2/gl2.h>\n#include <GLES2/gl2ext.h>\n",
        )
        .raw_line("use ndk_sys::ANativeWindow;")
        .blocklist_type("ANativeWindow")
        .allowlist_function(
            "egl(GetDisplay|Initialize|QueryString|ChooseConfig|CreateContext|DestroyContext|CreateWindowSurface|CreatePbufferSurface|DestroySurface|MakeCurrent|SwapBuffers|SwapInterval|GetError|GetProcAddress)\
            |gl(GetString|Viewport|ClearColor|Clear|Enable|Disable|BlendFunc|CreateShader|ShaderSource|CompileShader|GetShaderiv|GetShaderInfoLog|DeleteShader|CreateProgram|AttachShader|LinkProgram|GetProgramiv|GetProgramInfoLog|DeleteProgram|UseProgram|GetUniformLocation|GetAttribLocation|Uniform1i|Uniform1f|EnableVertexAttribArray|DisableVertexAttribArray|VertexAttribPointer|ActiveTexture|GenTextures|BindTexture|DeleteTextures|TexParameteri|DrawArrays|Flush|GenFramebuffers|BindFramebuffer|FramebufferTexture2D|CheckFramebufferStatus|DeleteFramebuffers)",
        )
        .allowlist_type(
            "EGL(Display|Config|Context|Surface|ImageKHR|SyncKHR|ClientBuffer|Boolean|int|NativeWindowType|NativeDisplayType)",
        )
        .allowlist_var(
            "EGL_(FALSE|TRUE|NONE|RED_SIZE|GREEN_SIZE|BLUE_SIZE|ALPHA_SIZE|SURFACE_TYPE|RENDERABLE_TYPE|PBUFFER_BIT|WINDOW_BIT|OPENGL_ES3_BIT|CONTEXT_CLIENT_VERSION|WIDTH|HEIGHT|EXTENSIONS|IMAGE_PRESERVED_KHR|NATIVE_BUFFER_ANDROID|SYNC_NATIVE_FENCE_ANDROID|SYNC_NATIVE_FENCE_FD_ANDROID)\
            |GL_(VENDOR|RENDERER|VERSION|COLOR_BUFFER_BIT|TRIANGLE_STRIP|FLOAT|BLEND|ONE|ONE_MINUS_SRC_ALPHA|TEXTURE0|TEXTURE_2D|TEXTURE_EXTERNAL_OES|TEXTURE_MAG_FILTER|TEXTURE_MIN_FILTER|TEXTURE_WRAP_S|TEXTURE_WRAP_T|LINEAR|CLAMP_TO_EDGE|VERTEX_SHADER|FRAGMENT_SHADER|COMPILE_STATUS|LINK_STATUS|FRAMEBUFFER|COLOR_ATTACHMENT0|FRAMEBUFFER_COMPLETE)",
        );
    rust_build_support::write_bindings(egl_builder, "egl_gles_sys.rs", "Android EGL/GLES2");
}
