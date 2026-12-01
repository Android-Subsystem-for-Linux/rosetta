cmake_minimum_required(VERSION 3.22.1)
project(rose LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(NOT DEFINED ROSE_GENERATED_PROTO_DIR OR "${ROSE_GENERATED_PROTO_DIR}" STREQUAL "")
    message(FATAL_ERROR "ROSE_GENERATED_PROTO_DIR must point to protoc C++ output")
endif()
if(NOT DEFINED ROSE_GENERATED_VERSION_DIR OR "${ROSE_GENERATED_VERSION_DIR}" STREQUAL "")
    message(FATAL_ERROR "ROSE_GENERATED_VERSION_DIR must point to rose_version.h directory")
endif()

find_package(Threads REQUIRED)
find_package(absl CONFIG REQUIRED)
find_package(protobuf CONFIG REQUIRED)
find_package(httplib CONFIG REQUIRED)
find_package(nlohmann_json CONFIG REQUIRED)
find_package(MbedTLS CONFIG REQUIRED)
find_package(re2 CONFIG REQUIRED)
find_package(CLI11 CONFIG REQUIRED)
find_package(GTest CONFIG REQUIRED)

find_path(NGHTTP2_INCLUDE_DIR NAMES nghttp2/nghttp2.h REQUIRED)
find_library(NGHTTP2_LIBRARY NAMES nghttp2 REQUIRED)
add_library(nghttp2::nghttp2 STATIC IMPORTED)
set_target_properties(nghttp2::nghttp2 PROPERTIES
    IMPORTED_LOCATION "${NGHTTP2_LIBRARY}"
    INTERFACE_INCLUDE_DIRECTORIES "${NGHTTP2_INCLUDE_DIR}"
)

# Generated protobuf sources (third-party codegen; suppress strict project warnings here).
set(ROSE_PROTO_SRCS
    "${ROSE_GENERATED_PROTO_DIR}/rosetta/hosted/bindings.pb.cc"
    "${ROSE_GENERATED_PROTO_DIR}/rosetta/hosted/trace.pb.cc"
    "${ROSE_GENERATED_PROTO_DIR}/rosetta/runsc/runsc.pb.cc"
    "${ROSE_GENERATED_PROTO_DIR}/sandboxexec/proto/sandbox_options.pb.cc"
)
add_library(rose_proto STATIC ${ROSE_PROTO_SRCS})
target_include_directories(rose_proto PUBLIC "${ROSE_GENERATED_PROTO_DIR}")
target_link_libraries(rose_proto PUBLIC protobuf::libprotobuf)
target_compile_options(rose_proto PRIVATE -w)

set(ROSE_CORE_SRCS
    src/adb/adb.cpp
    src/cli/flags.cpp
    src/docker/docker_cmd.cpp
    src/docker/listener.cpp
    src/grpc/h2_server.cpp
    src/http/h2_client.cpp
    src/platform/cancel.cpp
    src/platform/net.cpp
    src/platform/net_addr.cpp
    src/platform/npipe_win.cpp
    src/platform/npipe_win_nt.c
    src/platform/process.cpp
    src/platform/random.cpp
    src/rose_app.cpp
    src/runsc/cmd_line.cpp
    src/runsc/cmd_line_inspect.cpp
    src/runsc/cmd_line_sub.cpp
    src/runsc/cmd_metric_server.cpp
    src/runsc/cmd_port_forward.cpp
    src/runsc/cmd_spec.cpp
    src/runsc/cmd_statefile.cpp
    src/runsc/cmd_trace.cpp
    src/runsc/edge_session.cpp
    src/runsc/prometheus.cpp
    src/runsc/runsc_cmd.cpp
)
add_library(rose_core STATIC ${ROSE_CORE_SRCS})
set_source_files_properties(src/platform/npipe_win_nt.c PROPERTIES
    COMPILE_OPTIONS "-std=gnu11;-Wno-pedantic"
)
target_include_directories(rose_core PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
    "${ROSE_GENERATED_VERSION_DIR}"
)
target_compile_options(rose_core PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_link_libraries(rose_core PUBLIC
    rose_proto
    absl::time
    absl::strings
    nghttp2::nghttp2
    httplib::httplib
    nlohmann_json::nlohmann_json
    MbedTLS::mbedcrypto
    re2::re2
    CLI11::CLI11
    Threads::Threads
)

# Link with .elf suffix without -s so apelink can read ELF symbols before producing a stripped APE.
add_executable(rose_bin src/main.cpp)
set_target_properties(rose_bin PROPERTIES OUTPUT_NAME "rose" SUFFIX ".elf")
target_compile_options(rose_bin PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_link_libraries(rose_bin PRIVATE rose_core)

add_executable(rose_tests
    tests/adb_test.cpp
    tests/android_integration_test.cpp
    tests/cli_test.cpp
    tests/docker_and_metrics_test.cpp
    tests/edge_session_test.cpp
)
set_target_properties(rose_tests PROPERTIES OUTPUT_NAME "rose_tests" SUFFIX ".elf")
target_compile_options(rose_tests PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_link_libraries(rose_tests PRIVATE rose_core GTest::gtest_main)
