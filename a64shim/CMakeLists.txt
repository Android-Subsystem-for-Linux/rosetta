cmake_minimum_required(VERSION 3.22)
project(rosetta_a64shim LANGUAGES C)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
  message(FATAL_ERROR "a64shim 当前只构建 Android arm64-v8a")
endif()

get_filename_component(ROSETTA_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
add_subdirectory("${ROSETTA_ROOT}/third_party/corrosion"
                 "${CMAKE_CURRENT_BINARY_DIR}/corrosion")

corrosion_import_crate(
  MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
  CRATES a64shim
  CRATE_TYPES staticlib cdylib
  LOCKED)

set(SHIM_ARCHIVE "${CMAKE_CURRENT_BINARY_DIR}/staged/liba64shim.a")
add_custom_command(
  OUTPUT "${SHIM_ARCHIVE}"
  COMMAND "${CMAKE_COMMAND}" -E make_directory
          "${CMAKE_CURRENT_BINARY_DIR}/staged"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different
          "$<TARGET_FILE:a64shim-static>" "${SHIM_ARCHIVE}"
  DEPENDS a64shim-static
  VERBATIM)
if(CMAKE_BUILD_TYPE MATCHES "^(Release|RelWithDebInfo|MinSizeRel)$")
  # Rust staticlibs include prebuilt std objects even when profile.release.debug=0.
  add_custom_command(OUTPUT "${SHIM_ARCHIVE}" APPEND
    COMMAND "${CMAKE_STRIP}" --strip-debug "${SHIM_ARCHIVE}")
endif()
add_custom_target(a64shim_archive DEPENDS "${SHIM_ARCHIVE}")

# ---- :a64shim gradle 模块交付面:cdylib 进 jniLibs + uniffi Kotlin 生成 ----
set(A64SHIM_JNI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/jni/${CMAKE_BUILD_TYPE}")
set(A64SHIM_UNIFFI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/uniffi/${CMAKE_BUILD_TYPE}")
add_custom_target(a64shim_jni
  COMMAND "${CMAKE_COMMAND}" -E make_directory
          "${A64SHIM_JNI_DIR}/${CMAKE_ANDROID_ARCH_ABI}"
          "${A64SHIM_UNIFFI_DIR}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different
          "$<TARGET_FILE:a64shim-shared>"
          "${A64SHIM_JNI_DIR}/${CMAKE_ANDROID_ARCH_ABI}/liba64shim.so"
  COMMAND "${CMAKE_COMMAND}" -E env
          "CARGO_TARGET_DIR=${CMAKE_CURRENT_BINARY_DIR}/cargo-host"
          cargo run --quiet --locked
          --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/tools/uniffi-bindgen/Cargo.toml" --
          "$<TARGET_FILE:a64shim-shared>"
          "${CMAKE_CURRENT_SOURCE_DIR}/uniffi.toml"
          "${A64SHIM_UNIFFI_DIR}"
  DEPENDS a64shim-shared
  COMMENT "交付 liba64shim.so 并生成 uniffi Kotlin 绑定"
  VERBATIM)

file(GLOB_RECURSE SHIM_RUST_SOURCES CONFIGURE_DEPENDS
     "${CMAKE_CURRENT_SOURCE_DIR}/src/*.rs")
set(SHIM_HEADER "${CMAKE_CURRENT_BINARY_DIR}/generated/rosetta_shim.h")
add_custom_command(
  OUTPUT "${SHIM_HEADER}"
  COMMAND "${CMAKE_COMMAND}" -E make_directory
          "${CMAKE_CURRENT_BINARY_DIR}/generated"
  COMMAND "${CMAKE_COMMAND}" -E env
          "CARGO_TARGET_DIR=${CMAKE_CURRENT_BINARY_DIR}/cargo-host"
          cargo run --quiet --locked
          --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/tools/headergen/Cargo.toml" --
          "${CMAKE_CURRENT_BINARY_DIR}/generated"
  DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/tools/headergen/Cargo.toml"
          "${CMAKE_CURRENT_SOURCE_DIR}/tools/headergen/Cargo.lock"
          "${CMAKE_CURRENT_SOURCE_DIR}/tools/headergen/src/main.rs"
          "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml" ${SHIM_RUST_SOURCES}
  VERBATIM)
add_custom_target(a64shim_headers DEPENDS "${SHIM_HEADER}")
