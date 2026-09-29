cmake_minimum_required(VERSION 3.22)
project(rosetta_a64shim LANGUAGES C)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
  message(FATAL_ERROR "a64shim 当前只构建 Android arm64-v8a")
endif()

get_filename_component(ROSETTA_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(FRIDA_GUM_SOURCE "${ROSETTA_ROOT}/third_party/frida-gum")
set(FRIDA_GUM_BUILD "${FRIDA_GUM_SOURCE}/build/rosetta-android-arm64")
set(FRIDA_GUM_DEVKIT "${FRIDA_GUM_BUILD}/gum/devkit")
if(NOT CMAKE_SOURCE_DIR STREQUAL CMAKE_CURRENT_SOURCE_DIR)
  set(FRIDA_GUM_DEVKIT "${FRIDA_GUM_DEVKIT}" PARENT_SCOPE)
endif()
set(FRIDA_GUM_DEPS "${FRIDA_GUM_SOURCE}/deps")
if(DEFINED ENV{ANDROID_NDK_ROOT} AND NOT "$ENV{ANDROID_NDK_ROOT}" STREQUAL "")
  set(FRIDA_GUM_NDK "$ENV{ANDROID_NDK_ROOT}")
else()
  get_filename_component(ROSETTA_NDK_DIR "${CMAKE_ANDROID_NDK}" DIRECTORY)
  set(FRIDA_GUM_NDK "${ROSETTA_NDK_DIR}/29.0.14033849")
endif()
if(NOT EXISTS "${FRIDA_GUM_NDK}/source.properties")
  message(FATAL_ERROR "Frida Gum 17.17.0 需要 Android NDK r29；请安装或设置 ANDROID_NDK_ROOT")
endif()
file(STRINGS "${FRIDA_GUM_NDK}/source.properties" FRIDA_GUM_NDK_VERSION
     REGEX "^Pkg.Revision[ \t]*=[ \t]*29\\.")
if(NOT FRIDA_GUM_NDK_VERSION)
  message(FATAL_ERROR "Frida Gum 17.17.0 需要 Android NDK r29：${FRIDA_GUM_NDK}")
endif()
find_program(FRIDA_GUM_NINJA ninja REQUIRED)
add_custom_target(frida_gum_devkit
  COMMAND "${CMAKE_COMMAND}"
          "-DFRIDA_SOURCE=${FRIDA_GUM_SOURCE}"
          "-DFRIDA_BUILD=${FRIDA_GUM_BUILD}"
          "-DFRIDA_DEPS=${FRIDA_GUM_DEPS}"
          "-DFRIDA_NDK=${FRIDA_GUM_NDK}"
          "-DFRIDA_NINJA=${FRIDA_GUM_NINJA}"
          -P "${CMAKE_CURRENT_SOURCE_DIR}/cmake/BuildFridaGum.cmake"
  BYPRODUCTS "${FRIDA_GUM_DEVKIT}/frida-gum.h"
             "${FRIDA_GUM_DEVKIT}/libfrida-gum.a"
  VERBATIM)
add_subdirectory("${ROSETTA_ROOT}/third_party/corrosion"
                 "${CMAKE_CURRENT_BINARY_DIR}/corrosion")

corrosion_import_crate(
  MANIFEST_PATH "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
  CRATES a64shim
  CRATE_TYPES staticlib cdylib
  LOCKED)
corrosion_set_env_vars(a64shim "ROSETTA_GUM_DEVKIT=${FRIDA_GUM_DEVKIT}")
add_dependencies(_cargo-build_a64shim frida_gum_devkit)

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

# ---- :a64shim gradle 模块交付面:cdylib 进 jniLibs + uniffi Kotlin 生成 ----
set(A64SHIM_JNI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/jni")
set(A64SHIM_UNIFFI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/uniffi/kotlin")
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
