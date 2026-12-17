#[cfg(feature = "pulse-server")]
use std::path::PathBuf;
use std::{env, io};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return Ok(());
    }
    // oboe-sys uses the NDK static C++ runtime. Resolve its ABI when linking the final ELF.
    println!("cargo::rustc-link-arg=-Wl,-z,defs");
    #[cfg(feature = "pulse-server")]
    pulse()?;
    Ok(())
}

#[cfg(feature = "pulse-server")]
fn pulse() -> io::Result<()> {
    let path = |key| {
        env::var_os(key)
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other(format!("missing {key} from the Android Bazel build")))
    };
    let include = path("PULSE_INCLUDE_DIR")?;
    let bindings_header = path("PULSE_BINDINGS_HEADER")?;
    let clang = path("CLANG_PATH")?;
    let ndk_sysroot = clang
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prebuilt| prebuilt.join("sysroot"))
        .ok_or_else(|| io::Error::other(format!("invalid CLANG_PATH: {}", clang.display())))?;
    let android_api = env::var("PULSE_ANDROID_API").map_err(io::Error::other)?;
    let internal = include.join("pulseaudio");
    let mut builder = bindgen::Builder::default()
        .header(bindings_header.to_string_lossy().into_owned())
        .clang_arg(format!("--target=aarch64-linux-android{android_api}"))
        .clang_arg(format!("--sysroot={}", ndk_sysroot.display()))
        .clang_args(["-DHAVE_CONFIG_H", "-D_GNU_SOURCE"])
        .allowlist_function("pa_(threaded_mainloop_.*|core_new|cpu_init|native_protocol_(get|connect|unref)|native_options_(new|unref)|socket_server_(new_unix|set_callback|unref)|scache_(free_all|total_size|get_name_by_id|remove_item)|object_unref|hook_(connect|slot_free)|idxset_(size|first|next)|memblock_(new_pool|new_fixed|unref_fixed|unref|acquire|release)|sink_.*|rtpoll_.*|thread_mq_.*|asyncmsgq_(send|wait_for|post)|thread_(new|free)|channel_map_init_stereo|proplist_sets|bytes_to_usec|usec_to_bytes|rtclock_now)")
        .allowlist_var("PA_(MESSAGE_SHUTDOWN|SINK_MESSAGE_.*)")
        .allowlist_type("pa_(core_hook|sink_message|sink_input_state)(_t)?|pa_(suspend_cause|sink_flags|sample_format)_t")
        .generate_comments(false)
        .layout_tests(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for dir in [&internal, &include] {
        builder = builder.clang_arg(format!("-I{}", dir.display()));
    }
    builder
        .generate()
        .map_err(io::Error::other)?
        .write_to_file(path("OUT_DIR")?.join("pulse.rs"))?;
    for key in [
        "PULSE_INCLUDE_DIR",
        "PULSE_BINDINGS_HEADER",
        "CLANG_PATH",
        "PULSE_ANDROID_API",
    ] {
        println!("cargo::rerun-if-env-changed={key}");
    }
    Ok(())
}
