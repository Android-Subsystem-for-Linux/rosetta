cmake_minimum_required(VERSION 3.22.1)
project(rosetta_display LANGUAGES C CXX)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
    message(FATAL_ERROR "displaysys requires Android arm64-v8a")
endif()
if(NOT DEFINED WINSYS_RENDERER_DIR OR NOT EXISTS "${WINSYS_RENDERER_DIR}/lib/libgfxstream_backend.so")
    message(FATAL_ERROR "WINSYS_RENDERER_DIR must point to :winsys androidRendererOutput directory")
endif()
if(NOT ANDROID_PLATFORM MATCHES "^android-([0-9]+)$")
    message(FATAL_ERROR "Expected a numeric NDK ANDROID_PLATFORM, got ${ANDROID_PLATFORM}")
endif()
set(display_android_api "${CMAKE_MATCH_1}")

add_subdirectory("${CMAKE_CURRENT_SOURCE_DIR}/../3rdparty/corrosion"
                 "${CMAKE_CURRENT_BINARY_DIR}/corrosion")
corrosion_import_crate(
    MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
    CRATES rosetta-display
    CRATE_TYPES cdylib
    FEATURES android-display
    LOCKED)
corrosion_set_env_vars(rosetta_display
    "ROSETTA_GFXSTREAM_LIB_DIR=${WINSYS_RENDERER_DIR}/lib")

get_filename_component(ndk_bin "${CMAKE_AR}" DIRECTORY)
set(jni "${CMAKE_CURRENT_BINARY_DIR}/jni/arm64-v8a")
set(uniffi_dir "${CMAKE_CURRENT_BINARY_DIR}/uniffi")
set(gfxstream_dst "${jni}/libgfxstream_backend.so")

add_custom_command(
    OUTPUT "${gfxstream_dst}"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${jni}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "${WINSYS_RENDERER_DIR}/lib/libgfxstream_backend.so" "${gfxstream_dst}"
    DEPENDS "${WINSYS_RENDERER_DIR}/lib/libgfxstream_backend.so"
    VERBATIM)

configure_file("${CMAKE_CURRENT_SOURCE_DIR}/audit-symbols.cmake.in"
               "${CMAKE_CURRENT_BINARY_DIR}/audit-symbols.cmake" @ONLY)

add_custom_target(display_jni ALL
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${jni}" "${uniffi_dir}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "$<TARGET_FILE:rosetta_display-shared>" "${jni}/librosetta_display.so"
    COMMAND "${CMAKE_COMMAND}"
            "-DDISPLAY_ELF=${jni}/librosetta_display.so"
            "-DGFXSTREAM_ELF=${gfxstream_dst}"
            -P "${CMAKE_CURRENT_BINARY_DIR}/audit-symbols.cmake"
    COMMAND "${CMAKE_COMMAND}" -E env
            "CARGO_BUILD_RUSTC=$<TARGET_FILE:Rust::Rustc>"
            "$<TARGET_FILE:Rust::Cargo>" run --quiet --locked
            --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/../Cargo.toml"
            --package uniffi-bindgen-local --
            "$<TARGET_FILE:rosetta_display-shared>"
            "${CMAKE_CURRENT_SOURCE_DIR}/uniffi.toml"
            "${uniffi_dir}"
    DEPENDS rosetta_display-shared "${gfxstream_dst}"
    VERBATIM)
