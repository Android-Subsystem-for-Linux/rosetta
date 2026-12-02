find_program(MESON_EXECUTABLE NAMES meson REQUIRED NO_CMAKE_FIND_ROOT_PATH)
find_program(PKG_CONFIG_EXECUTABLE NAMES pkg-config pkgconf REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(pulse_source "${CMAKE_CURRENT_SOURCE_DIR}/../../3rdparty/pulseaudio")
set(pulse_build "${CMAKE_CURRENT_BINARY_DIR}/meson")
set(pulse_deps "${VCPKG_INSTALLED_DIR}/${VCPKG_TARGET_TRIPLET}")
corrosion_import_crate(
    MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
    CRATES rosetta-pulse-bionic
    CRATE_TYPES staticlib
    LOCKED)
set(pulse_compat "${CMAKE_CURRENT_BINARY_DIR}/librosetta_pulse_bionic.a")
corrosion_set_env_vars(rosetta_pulse_bionic
    "CC_aarch64_linux_android=${CMAKE_C_COMPILER}"
    "PULSE_BIONIC_HEADER=${CMAKE_CURRENT_BINARY_DIR}/bionic26.generated.h")

set(pulse_cross "${CMAKE_CURRENT_BINARY_DIR}/android.ini")
configure_file(android.ini.in "${pulse_cross}" @ONLY)

add_custom_command(
    OUTPUT "${pulse_build}/build.ninja"
    # Meson caches machine-file options. Recreate this private build when the machine file changes.
    COMMAND "${CMAKE_COMMAND}" -E rm -rf "${pulse_build}"
    COMMAND "${CMAKE_COMMAND}" -E env "NINJA=${CMAKE_MAKE_PROGRAM}"
            "${MESON_EXECUTABLE}" setup --buildtype=release --wrap-mode=nodownload
            --cross-file "${pulse_cross}" "${pulse_build}" "${pulse_source}"
            -Dauto_features=disabled -Ddaemon=true -Dclient=true -Dspeex=enabled
            -Ddatabase=simple -Ddoxygen=false -Dtests=false -Dman=false
            -Drunning-from-build-tree=false
    DEPENDS "${pulse_cross}" cargo-build_rosetta_pulse_bionic
    VERBATIM)

# Meson's Ninja graph tracks the upstream sources and the generated internal headers.
add_custom_target(rosetta_pulse
    COMMAND "${CMAKE_MAKE_PROGRAM}" -C "${pulse_build}" src/pulsecore/libprotocol-native.so
    DEPENDS "${pulse_build}/build.ninja" cargo-build_rosetta_pulse_bionic
    BYPRODUCTS
        "${pulse_build}/src/libpulsecommon-17.0.so"
        "${pulse_build}/src/pulse/libpulse.so"
        "${pulse_build}/src/pulsecore/libpulsecore-17.0.so"
        "${pulse_build}/src/pulsecore/libprotocol-native.so"
    VERBATIM)
