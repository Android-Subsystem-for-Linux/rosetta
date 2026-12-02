cmake_minimum_required(VERSION 3.22.1)
project(rosetta_audio LANGUAGES C CXX)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
    message(FATAL_ERROR "audiosys requires Android arm64-v8a")
endif()

add_subdirectory("${CMAKE_CURRENT_SOURCE_DIR}/../3rdparty/corrosion"
                 "${CMAKE_CURRENT_BINARY_DIR}/corrosion")
corrosion_import_crate(
    MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
    CRATES rosetta-audio
    CRATE_TYPES cdylib
    FEATURES pulse-server
    LOCKED)
get_filename_component(ndk_bin "${CMAKE_C_COMPILER}" DIRECTORY)
get_filename_component(ndk_toolchain "${ndk_bin}" DIRECTORY)
set(pulse_installed "${VCPKG_INSTALLED_DIR}/${VCPKG_TARGET_TRIPLET}")
corrosion_set_env_vars(rosetta_audio
    "CXXFLAGS_aarch64_linux_android=--target=${CMAKE_CXX_COMPILER_TARGET}"
    "PULSE_ANDROID_API=${PULSE_ANDROID_API}"
    "PULSE_INSTALLED=${pulse_installed}"
    "PULSE_NDK_TOOLCHAIN=${ndk_toolchain}")

set(jni "${CMAKE_CURRENT_BINARY_DIR}/jni/arm64-v8a")
set(pulse_jni "")
foreach(name IN ITEMS libpulsecommon-17.0.so libpulse.so libpulsecore-17.0.so libprotocol-native.so)
    add_custom_command(
        OUTPUT "${jni}/${name}"
        COMMAND "${CMAKE_COMMAND}" -E make_directory "${jni}"
        COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${pulse_installed}/lib/${name}" "${jni}/${name}"
        DEPENDS "${pulse_installed}/lib/${name}"
        VERBATIM)
    list(APPEND pulse_jni "${jni}/${name}")
endforeach()

set(uniffi_dir "${CMAKE_CURRENT_BINARY_DIR}/uniffi")
add_custom_target(audio_jni ALL
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${jni}" "${uniffi_dir}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "$<TARGET_FILE:rosetta_audio-shared>" "${jni}/librosetta_audio.so"
    COMMAND "${CMAKE_COMMAND}" -E env
            "CARGO_BUILD_RUSTC=$<TARGET_FILE:Rust::Rustc>"
            "$<TARGET_FILE:Rust::Cargo>" run --quiet --locked
            --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/../Cargo.toml"
            --package uniffi-bindgen-local --
            "$<TARGET_FILE:rosetta_audio-shared>"
            "${CMAKE_CURRENT_SOURCE_DIR}/uniffi.toml"
            "${uniffi_dir}"
    DEPENDS rosetta_audio-shared ${pulse_jni}
    VERBATIM)
