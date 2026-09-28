cmake_minimum_required(VERSION 3.22)
project(rosetta_core LANGUAGES C)

if(NOT ANDROID OR NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
  message(FATAL_ERROR "core 当前只构建 Android arm64-v8a")
endif()

get_filename_component(REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(GO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}")
file(MAKE_DIRECTORY "${REPO_ROOT}/.tools/tmp")
set(GO_ENV
  "GOMODCACHE=${REPO_ROOT}/.tools/gomodcache"
  "GOCACHE=${REPO_ROOT}/.tools/gocache"
  "GOPATH=${REPO_ROOT}/.tools/gopath"
  "GOTMPDIR=${REPO_ROOT}/.tools/tmp"
  "TMPDIR=${REPO_ROOT}/.tools/tmp")
add_subdirectory("${REPO_ROOT}/a64shim" "${CMAKE_BINARY_DIR}/a64shim")

add_custom_target(box64_guest_runtime
  COMMAND "${REPO_ROOT}/core/cmake/build_box64.sh"
  BYPRODUCTS "${REPO_ROOT}/core/pkg/sentry/extensions/systemruntime/assets/box64"
  VERBATIM)

set(TOOLS_BIN "${CMAKE_BINARY_DIR}/go-tools")
set(GOMOBILE "${TOOLS_BIN}/gomobile")
set(GOBIND "${TOOLS_BIN}/gobind")
add_custom_command(
  OUTPUT "${GOMOBILE}" "${GOBIND}"
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${TOOLS_BIN}"
  COMMAND "${CMAKE_COMMAND}" -E env ${GO_ENV}
          go build -o "${GOMOBILE}" golang.org/x/mobile/cmd/gomobile
  COMMAND "${CMAKE_COMMAND}" -E env ${GO_ENV}
          go build -o "${GOBIND}" golang.org/x/mobile/cmd/gobind
  WORKING_DIRECTORY "${GO_ROOT}"
  DEPENDS "${GO_ROOT}/go.mod" "${GO_ROOT}/go.sum"
  VERBATIM)
add_custom_target(core_go_tools DEPENDS "${GOMOBILE}" "${GOBIND}")

set(BUF "${TOOLS_BIN}/buf")
set(PROTOC_GEN_GO "${TOOLS_BIN}/protoc-gen-go")
set(PROTOC_GEN_GO_GRPC "${TOOLS_BIN}/protoc-gen-go-grpc")
add_custom_command(
  OUTPUT "${BUF}" "${PROTOC_GEN_GO}" "${PROTOC_GEN_GO_GRPC}"
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${TOOLS_BIN}"
  COMMAND "${CMAKE_COMMAND}" -E env ${GO_ENV}
          go build -o "${BUF}" github.com/bufbuild/buf/cmd/buf
  COMMAND "${CMAKE_COMMAND}" -E env ${GO_ENV}
          go build -o "${PROTOC_GEN_GO}" google.golang.org/protobuf/cmd/protoc-gen-go
  COMMAND "${CMAKE_COMMAND}" -E env ${GO_ENV}
          go build -o "${PROTOC_GEN_GO_GRPC}" google.golang.org/grpc/cmd/protoc-gen-go-grpc
  WORKING_DIRECTORY "${GO_ROOT}"
  DEPENDS "${GO_ROOT}/go.mod" "${GO_ROOT}/go.sum"
  VERBATIM)
add_custom_target(core_proto_tools DEPENDS "${BUF}" "${PROTOC_GEN_GO}" "${PROTOC_GEN_GO_GRPC}")
add_custom_target(core_proto_gen
  COMMAND "${CMAKE_COMMAND}" -E env
          "PATH=${TOOLS_BIN}:$ENV{PATH}"
          ${GO_ENV}
          "${BUF}" generate proto --template "${REPO_ROOT}/buf.gen.yaml"
  WORKING_DIRECTORY "${REPO_ROOT}"
  DEPENDS core_proto_tools
  VERBATIM)

set(AAR "${GO_ROOT}/build/aar/core.aar")
set(SOURCES_JAR "${GO_ROOT}/build/aar/core-sources.jar")
set(SHIM_A "${CMAKE_BINARY_DIR}/a64shim/staged/liba64shim.a")
set(SHIM_INCLUDE "${CMAKE_BINARY_DIR}/a64shim/generated")
set(FRIDA_A "${FRIDA_GUM_DEVKIT}/libfrida-gum.a")

add_custom_target(rosetta_aar
  COMMAND "${CMAKE_COMMAND}"
          "-DGOMOBILE=${GOMOBILE}"
          "-DTOOLS_BIN=${TOOLS_BIN}"
          "-DNDK_HOME=${CMAKE_ANDROID_NDK}"
          "-DREPO_ROOT=${REPO_ROOT}"
          "-DGO_ROOT=${GO_ROOT}"
          "-DSHIM_A=${SHIM_A}"
          "-DSHIM_INCLUDE=${SHIM_INCLUDE}"
          "-DFRIDA_A=${FRIDA_A}"
          "-DOUTPUT=${AAR}"
          -P "${CMAKE_CURRENT_SOURCE_DIR}/cmake/GomobileBind.cmake"
  WORKING_DIRECTORY "${GO_ROOT}"
  BYPRODUCTS "${AAR}" "${SOURCES_JAR}"
  DEPENDS a64shim_archive a64shim_headers core_go_tools core_proto_gen box64_guest_runtime
  USES_TERMINAL
  VERBATIM)
