use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return Ok(());
    }
    println!("cargo::rustc-link-arg=-Wl,-z,defs");
    oboe_cxx()?;
    #[cfg(feature = "pulse-server")]
    pulse()?;
    Ok(())
}

fn oboe_cxx() -> io::Result<()> {
    println!("cargo::rerun-if-env-changed=OBOE_HEADER");
    let oboe_header = env::var_os("OBOE_HEADER")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("missing OBOE_HEADER from the Android Bazel build"))?;
    let oboe_inc = oboe_header.parent().and_then(Path::parent).ok_or_else(|| {
        io::Error::other(format!("invalid OBOE_HEADER: {}", oboe_header.display()))
    })?;

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("crate directory"));
    let oboe_rs = manifest_dir.join("src/oboe.rs");
    let bridge_dir = manifest_dir.join("src/oboe");
    let bridge_hpp = bridge_dir.join("bridge.hpp");
    let bridge_cc = bridge_dir.join("bridge.cc");
    println!("cargo::rerun-if-changed={}", oboe_rs.display());
    println!("cargo::rerun-if-changed={}", bridge_hpp.display());
    println!("cargo::rerun-if-changed={}", bridge_cc.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut cxx = cxx_build::bridge(&oboe_rs);
    let generated_hdr = find_named_file(&out_dir.join("cxxbridge"), "oboe.rs.h")
        .ok_or_else(|| io::Error::other("cxx_build did not emit oboe.rs.h"))?;
    fs::copy(&generated_hdr, out_dir.join("oboe_cxxbridge.h"))?;
    cxx.file(&bridge_cc)
        .include(&out_dir)
        .include(&bridge_dir)
        .include(oboe_inc)
        .std("c++17")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .flag_if_supported("-Werror");
    cxx.compile("rosetta-audio-oboe-bridge");
    // cxx-build creates symlinks under OUT_DIR/cxxbridge pointing into sandbox inputs; remove
    // them once the archive is built so Bazel actions never leave dangling links.
    let _ = fs::remove_dir_all(out_dir.join("cxxbridge"));
    Ok(())
}

fn find_named_file(dir: &Path, target_name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_named_file(&path, target_name)
        {
            return Some(found);
        }
    }
    None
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
