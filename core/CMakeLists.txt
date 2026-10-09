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

if(NOT DEFINED ROSETTA_AAR_DIR)
  message(FATAL_ERROR "core requires a variant-specific ROSETTA_AAR_DIR")
endif()
set(AAR "${ROSETTA_AAR_DIR}/core.aar")
set(SOURCES_JAR "${ROSETTA_AAR_DIR}/core-sources.jar")

add_custom_target(rosetta_aar
  COMMAND "${CMAKE_COMMAND}"
          "-DGOMOBILE=${GOMOBILE}"
          "-DTOOLS_BIN=${TOOLS_BIN}"
          "-DNDK_HOME=${CMAKE_ANDROID_NDK}"
          "-DREPO_ROOT=${REPO_ROOT}"
          "-DGO_ROOT=${GO_ROOT}"
          "-DOUTPUT=${AAR}"
          -P "${CMAKE_CURRENT_SOURCE_DIR}/cmake/GomobileBind.cmake"
  WORKING_DIRECTORY "${GO_ROOT}"
  BYPRODUCTS "${AAR}" "${SOURCES_JAR}"
  DEPENDS core_go_tools
  USES_TERMINAL
  VERBATIM)
