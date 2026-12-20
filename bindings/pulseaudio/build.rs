use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let include = rust_build_support::env_path("PULSE_INCLUDE_DIR");
    let bindings_header = rust_build_support::env_path("PULSE_BINDINGS_HEADER");
    let internal = include.join("pulseaudio");
    let builder = rust_build_support::android_ndk_bindgen("PULSE_ANDROID_API")
        .header(bindings_header.to_string_lossy().into_owned())
        .clang_args(["-DHAVE_CONFIG_H", "-D_GNU_SOURCE"])
        .clang_arg(format!("-I{}", internal.display()))
        .clang_arg(format!("-I{}", include.display()))
        .allowlist_function("pa_(threaded_mainloop_.*|core_(new|set_configured_default_source)|cpu_init|native_protocol_(get|connect|unref)|native_options_(new|unref)|socket_server_(new_unix|set_callback|unref)|scache_(free_all|total_size|get_name_by_id|remove_item)|object_unref|hook_(connect|slot_free)|idxset_(size|first|next)|memblock_(new|new_pool|new_fixed|unref_fixed|unref|acquire|release|get_length)|sink_.*|source_.*|rtpoll_.*|thread_mq_.*|asyncmsgq_(send|wait_for|post)|thread_(new|free)|channel_map_init_(mono|stereo)|proplist_sets|bytes_to_usec|usec_to_bytes|rtclock_now)")
        .allowlist_var("PA_(MESSAGE_SHUTDOWN|SINK_MESSAGE_.*)")
        .allowlist_type("pa_(core_hook|sink_message|sink_input_state|source_message|source_output_state)(_t)?|pa_(suspend_cause|sink_flags|source_flags|source_state|sample_format)_t|pa_source(_new_data|_output(_new_data)?)?")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    rust_build_support::write_bindings(builder, "pulse.rs", "PulseAudio");
}
