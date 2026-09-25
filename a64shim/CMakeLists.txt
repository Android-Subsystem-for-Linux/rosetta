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
  CRATE_TYPES staticlib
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
add_custom_target(a64shim_archive DEPENDS "${SHIM_ARCHIVE}")

file(GLOB_RECURSE SHIM_RUST_SOURCES CONFIGURE_DEPENDS
     "${CMAKE_CURRENT_SOURCE_DIR}/src/*.rs")
set(SHIM_HEADER "${CMAKE_CURRENT_BINARY_DIR}/generated/rosetta_shim.h")
add_custom_command(
  OUTPUT "${SHIM_HEADER}"
  COMMAND "${CMAKE_COMMAND}" -E make_directory
          "${CMAKE_CURRENT_BINARY_DIR}/generated"
  COMMAND "${CMAKE_COMMAND}" -E env
          "ANDROID_NDK=${CMAKE_ANDROID_NDK}"
          "CARGO_TARGET_DIR=${CMAKE_CURRENT_BINARY_DIR}/cargo-host"
          cargo run --quiet --locked
          --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
          --features host-tools --bin gen_native_headers --
          "${CMAKE_CURRENT_BINARY_DIR}/generated"
  DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
          "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.lock" ${SHIM_RUST_SOURCES}
  VERBATIM)
add_custom_target(a64shim_headers DEPENDS "${SHIM_HEADER}")
