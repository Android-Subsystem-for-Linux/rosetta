cmake_minimum_required(VERSION 3.22)
project(rosetta_dbt_probe LANGUAGES C)
get_filename_component(REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
add_subdirectory("${REPO_ROOT}/third_party/corrosion" "${CMAKE_CURRENT_BINARY_DIR}/corrosion")
corrosion_import_crate(MANIFEST_PATH "${REPO_ROOT}/a64shim/probes/Cargo.toml"
                      CRATES a64shim-probes CRATE_TYPES cdylib LOCKED)
# 依赖 crate 也声明了 cdylib,其链接同样必须使用 Android 目标参数。
corrosion_set_env_vars(a64shim_probes
  "CFLAGS_aarch64_linux_android=--target=${CMAKE_C_COMPILER_TARGET}"
  "CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS=-Clink-arg=--target=aarch64-linux-android26 -Clink-arg=--sysroot=${CMAKE_SYSROOT} -Clink-arg=-Wl,-z,max-page-size=16384")
set(GOPROBE_LIBRARY "${CMAKE_CURRENT_BINARY_DIR}/libgoprobe.so")
add_custom_command(OUTPUT "${GOPROBE_LIBRARY}"
  COMMAND "${CMAKE_COMMAND}" -E env
    "GOOS=android" "GOARCH=arm64" "CGO_ENABLED=1" "CC=${CMAKE_C_COMPILER}"
    "CGO_CFLAGS=--target=aarch64-linux-android26 --sysroot=${CMAKE_SYSROOT}"
    "CGO_LDFLAGS=--target=aarch64-linux-android26 --sysroot=${CMAKE_SYSROOT} -Wl,-z,max-page-size=16384"
    "GOMODCACHE=${REPO_ROOT}/.tools/gomodcache" "GOCACHE=${REPO_ROOT}/.tools/gocache"
    "GOPATH=${REPO_ROOT}/.tools/gopath" "GOTMPDIR=${REPO_ROOT}/.tools/tmp" "TMPDIR=${REPO_ROOT}/.tools/tmp"
    go build -buildvcs=false -buildmode=c-shared -o "${GOPROBE_LIBRARY}" .
  WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/go_runtime"
  DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/go_runtime/main.go" VERBATIM)
add_custom_target(build_goprobe DEPENDS "${GOPROBE_LIBRARY}")
add_library(goprobe SHARED IMPORTED GLOBAL)
set_target_properties(goprobe PROPERTIES IMPORTED_LOCATION "${GOPROBE_LIBRARY}")
add_dependencies(goprobe build_goprobe)
set(PROBE_JNI "${CMAKE_CURRENT_SOURCE_DIR}/build/generated/jni/arm64-v8a")
add_custom_target(stage_probe_native
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${PROBE_JNI}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different "$<TARGET_FILE:a64shim_probes-shared>" "${PROBE_JNI}/liba64shim_probes.so"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${GOPROBE_LIBRARY}" "${PROBE_JNI}/libgoprobe.so"
  DEPENDS a64shim_probes-shared build_goprobe VERBATIM)
