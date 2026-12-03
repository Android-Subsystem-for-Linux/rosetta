find_program(BAZEL NAMES bazel bazelisk REQUIRED)
set(gfx "${winsys_third_party}/gfxstream")
set(gfx_output "${CMAKE_CURRENT_BINARY_DIR}/gfxstream-output")
file(MAKE_DIRECTORY "${gfx_output}")
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    set(gfx_mode dbg)
else()
    set(gfx_mode opt)
endif()
set(gfx_repo_flags
    --lockfile_mode=off
    "--repo_env=CARGO_HTTP_MULTIPLEXING=false"
    "--override_repository=${WINSYS_LLVM_TOOLCHAIN_NAME}=${WINSYS_LLVM_TOOLCHAIN_REPO}"
    "--override_repository=rules_rust++rust_host_tools+rust_host_tools=${WINSYS_RUST_TOOLCHAIN_REPO}"
    "--inject_repository=winsys_rust=${WINSYS_RUST_TOOLCHAIN_REPO}"
)
set(gfx_flags
    ${gfx_repo_flags}
    "--platforms=@toolchains_llvm//platforms:linux-aarch64"
    "--extra_toolchains=@llvm_toolchain//:all"
    "--extra_toolchains=@winsys_rust//:all"
    "--compilation_mode=${gfx_mode}"
    "--symlink_prefix=${gfx_output}/bazel-"
    "--linkopt=-Wl,--disable-new-dtags"
    "--linkopt=-Wl,-rpath,$ORIGIN:$ORIGIN/.."
)

execute_process(
    COMMAND "${BAZEL}" query ${gfx_repo_flags} --noshow_progress --output=location
        @mesa//:mesa_gfxstream_guest_android
    WORKING_DIRECTORY "${gfx}"
    OUTPUT_VARIABLE mesa_location
    OUTPUT_STRIP_TRAILING_WHITESPACE
    COMMAND_ERROR_IS_FATAL ANY
)
if(NOT mesa_location MATCHES "^(.+)/BUILD(\\.bazel)?:[0-9]+:")
    message(FATAL_ERROR "Unexpected Mesa repository location: ${mesa_location}")
endif()
set(winsys_mesa_source "${CMAKE_MATCH_1}")

set(gfx_libraries
    guest/egl/libEGL_emulation.so
    guest/GLESv1/libGLESv1_CM_emulation.so guest/GLESv2/libGLESv2_emulation.so
    guest/GLESv1_enc/libGLESv1_enc.so guest/GLESv2_enc/libGLESv2_enc.so
    guest/OpenglCodecCommon/libOpenglCodecCommon.so guest/OpenglSystemCommon/libOpenglSystemCommon.so)
set(outputs "")
set(copies "")
foreach(path IN LISTS gfx_libraries)
    get_filename_component(name "${path}" NAME)
    list(APPEND outputs "${winsys_libdir}/winsys/${name}")
    list(APPEND copies COMMAND "${CMAKE_COMMAND}" -E copy_if_different
        "${gfx_output}/bazel-bin/${path}" "${winsys_libdir}/winsys/${name}")
endforeach()
# 源码在子模块里，每次构建都交给 Bazel 自己的增量判断；未变化的库不改动时间戳。
add_custom_target(gfxstream-guest
    COMMAND "${BAZEL}" build ${gfx_flags}
        //guest/egl:gfxstream_guest_egl
        //guest/GLESv1:gfxstream_guest_glesv1
        //guest/GLESv2:gfxstream_guest_glesv2
        //guest/GLESv1_enc:gfxstream_guest_glesv1encoder_shared
        //guest/GLESv2_enc:gfxstream_guest_glesv2encoder_shared
        //guest/OpenglCodecCommon:gfxstream_guest_openglcodeccommon_shared
        //guest/OpenglSystemCommon:gfxstream_guest_openglsystemcommon_shared
    ${copies}
    BYPRODUCTS ${outputs}
    WORKING_DIRECTORY "${gfx}" VERBATIM)

set(window_env
    "CARGO_TARGET_DIR=${cargo_dir}"
    "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${WINSYS_CARGO_LINKER}"
    "CXX_aarch64_unknown_linux_gnu=${WINSYS_CARGO_CXX}"
    "AR_aarch64_unknown_linux_gnu=${WINSYS_CARGO_AR}"
    "WINSYS_GUEST_SYSROOT=${WINSYS_GUEST_SYSROOT}"
    "WINSYS_GFXSTREAM_SOURCE=${gfx}"
    "WINSYS_GFXSTREAM_LIBDIR=${winsys_libdir}/winsys"
    "WINSYS_MESA_SOURCE=${winsys_mesa_source}"
)
add_custom_target(winsys-clippy
    COMMAND "${CMAKE_COMMAND}" -E env ${window_env}
        "${CARGO}" clippy --locked --target "${WINSYS_RUST_TARGET}" --all-targets
        -p winsys -p winsys-platform -p winsys-window -p wlroots-rosetta -- -D warnings
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)

set(companion "${winsys_libdir}/winsys/libwinsys-window.so")
file(GLOB_RECURSE window_sources CONFIGURE_DEPENDS gfxstream/src/*.rs gfxstream/include/*.hpp)
add_custom_command(OUTPUT "${companion}"
    COMMAND "${CMAKE_COMMAND}" -E env ${window_env}
        "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic"
        "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/gfxstream/Cargo.toml"
        --locked --release --target "${WINSYS_RUST_TARGET}"
    COMMAND "${CMAKE_COMMAND}" -E copy
        "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwinsys_window.so" "${companion}"
    DEPENDS gfxstream-guest ${outputs} ${window_sources} gfxstream/api.rs gfxstream/build.rs gfxstream/Cargo.toml ../Cargo.toml ../Cargo.lock
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)
add_custom_target(winsys-window ALL DEPENDS "${companion}")
install(FILES ${outputs} "${companion}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/winsys")
install(FILES "${gfx}/LICENSE" DESTINATION "${CMAKE_INSTALL_DATADIR}/licenses/winsys/gfxstream")
