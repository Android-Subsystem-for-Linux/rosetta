cmake_minimum_required(VERSION 3.22)
project(rosetta_shim LANGUAGES C)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
  message(FATAL_ERROR "shim 当前只构建 Android arm64-v8a")
endif()

get_filename_component(ROSETTA_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
add_subdirectory("${ROSETTA_ROOT}/third_party/corrosion"
                 "${CMAKE_CURRENT_BINARY_DIR}/corrosion")

corrosion_import_crate(
  MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
  CRATES shim
  CRATE_TYPES cdylib
  LOCKED)
corrosion_set_env_vars(shim "GO=${GO_EXECUTABLE}")

# 同一 Rust 产物同时进入 jniLibs 并生成 UniFFI Kotlin 绑定。
set(SHIM_JNI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/jni/${CMAKE_BUILD_TYPE}")
set(SHIM_UNIFFI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/uniffi/${CMAKE_BUILD_TYPE}")
add_custom_target(shim_jni
  COMMAND "${CMAKE_COMMAND}" -E make_directory
          "${SHIM_JNI_DIR}/${CMAKE_ANDROID_ARCH_ABI}"
          "${SHIM_UNIFFI_DIR}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different
          "$<TARGET_FILE:shim-shared>"
          "${SHIM_JNI_DIR}/${CMAKE_ANDROID_ARCH_ABI}/libshim.so"
  COMMAND "${CMAKE_COMMAND}" -E env
          "CARGO_BUILD_RUSTC=$<TARGET_FILE:Rust::Rustc>"
          "$<TARGET_FILE:Rust::Cargo>" run --quiet --locked
          --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/tools/uniffi-bindgen/Cargo.toml" --
          "$<TARGET_FILE:shim-shared>"
          "${CMAKE_CURRENT_SOURCE_DIR}/uniffi.toml"
          "${SHIM_UNIFFI_DIR}"
  DEPENDS shim-shared
  COMMENT "交付 libshim.so 并生成 UniFFI Kotlin 绑定"
  VERBATIM)
