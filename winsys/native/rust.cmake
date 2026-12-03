find_program(CARGO cargo REQUIRED)
find_program(RUSTC rustc REQUIRED)
set(WINSYS_RUST_TARGET "aarch64-unknown-linux-gnu" CACHE STRING "Linux guest Rust target")
set(cargo_dir "${CMAKE_BINARY_DIR}/cargo")
set(winsys_cargo_env
    "CARGO_TARGET_DIR=${cargo_dir}"
    "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${WINSYS_CARGO_LINKER}"
    "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic"
)

foreach(name libGL.so.1 libGL.so libOpenGL.so.0 libOpenGL.so libEGL.so.1)
    file(CREATE_LINK libmobileglues.so "${winsys_libdir}/${name}" SYMBOLIC)
    install(FILES "${winsys_libdir}/${name}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
endforeach()

# The Linux runtime ABI is libEGL.so.1. Reserving the unversioned SDK name for
# the linker also keeps MobileGlues' own dlopen("libEGL.so") on its private EGL.
file(REMOVE "${winsys_libdir}/libEGL.so")
file(GENERATE OUTPUT "${winsys_libdir}/libEGL.so" CONTENT "INPUT ( libEGL.so.1 )\n")
install(FILES "${winsys_libdir}/libEGL.so" DESTINATION "${CMAKE_INSTALL_LIBDIR}")

set(platform_so "${winsys_libdir}/winsys/libwinsys-platform.so")
file(GLOB_RECURSE platform_sources CONFIGURE_DEPENDS platform/src/*.rs)
add_custom_command(OUTPUT "${platform_so}"
    COMMAND "${CMAKE_COMMAND}" -E env ${winsys_cargo_env}
        "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/platform/Cargo.toml"
        --locked --release --target "${WINSYS_RUST_TARGET}"
    COMMAND "${CMAKE_COMMAND}" -E copy "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwinsys_platform.so" "${platform_so}"
    DEPENDS ${platform_sources} platform/Cargo.toml platform/build.rs gfxstream/api.rs ../Cargo.toml ../Cargo.lock VERBATIM)
add_custom_target(winsys-platform ALL DEPENDS "${platform_so}")
add_dependencies(winsys-platform mobileglues-build)
install(FILES "${platform_so}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/winsys")

set(wlroots_so "${winsys_libdir}/libwlroots-rosetta.so")
file(GLOB_RECURSE wlroots_sources CONFIGURE_DEPENDS wlroots/src/*.rs)
add_custom_command(OUTPUT "${wlroots_so}"
    COMMAND "${CMAKE_COMMAND}" -E env ${winsys_cargo_env}
        "WINSYS_GUEST_SYSROOT=${WINSYS_GUEST_SYSROOT}"
        "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/wlroots/Cargo.toml"
        --locked --release --target "${WINSYS_RUST_TARGET}"
    COMMAND "${CMAKE_COMMAND}" -E copy "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwlroots_rosetta.so" "${wlroots_so}"
    DEPENDS ${wlroots_sources} wlroots/Cargo.toml wlroots/build.rs wlroots/wrapper.h wlroots/exports.map
        ../proto/src/main/proto/rosetta/display/display.proto ../Cargo.toml ../Cargo.lock VERBATIM)
add_custom_target(wlroots-rosetta ALL DEPENDS "${wlroots_so}")
install(FILES "${wlroots_so}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
