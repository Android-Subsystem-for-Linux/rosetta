cmake_minimum_required(VERSION 3.22.1)
project(devtools LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(NOT DEFINED DEVTOOLS_BUNDLE_JS OR "${DEVTOOLS_BUNDLE_JS}" STREQUAL "")
    message(FATAL_ERROR "DEVTOOLS_BUNDLE_JS must point to the esbuild main bundle")
endif()
if(NOT DEFINED DEVTOOLS_TEST_BUNDLE_JS OR "${DEVTOOLS_TEST_BUNDLE_JS}" STREQUAL "")
    message(FATAL_ERROR "DEVTOOLS_TEST_BUNDLE_JS must point to the esbuild test bundle")
endif()

find_package(Threads REQUIRED)
find_package(qjs CONFIG REQUIRED)

# 同源 vcpkg quickjs-ng 宿主工具，确保 qjsc 字节码版本与目标 libqjs.a 完全一致。
find_program(QJSC_EXECUTABLE
    NAMES qjsc
    PATHS "${VCPKG_INSTALLED_DIR}/${VCPKG_HOST_TRIPLET}/tools/quickjs-ng"
    NO_DEFAULT_PATH
    NO_CMAKE_FIND_ROOT_PATH
    REQUIRED
)

set(DEVTOOLS_BYTECODE_DIR "${CMAKE_CURRENT_BINARY_DIR}/generated/bytecode")
set(DEVTOOLS_BUNDLE_SOURCE "${DEVTOOLS_BYTECODE_DIR}/main.c")
set(DEVTOOLS_TEST_BUNDLE_SOURCE "${DEVTOOLS_BYTECODE_DIR}/tests.c")

add_custom_command(
    OUTPUT "${DEVTOOLS_BUNDLE_SOURCE}"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${DEVTOOLS_BYTECODE_DIR}"
    COMMAND "${QJSC_EXECUTABLE}"
            -m -s
            -M devtools:sys -M devtools:h2 -M devtools:npipe
            -N devtools_bundle
            -o "${DEVTOOLS_BUNDLE_SOURCE}"
            "${DEVTOOLS_BUNDLE_JS}"
    DEPENDS "${DEVTOOLS_BUNDLE_JS}" "${QJSC_EXECUTABLE}"
    VERBATIM
)

add_custom_command(
    OUTPUT "${DEVTOOLS_TEST_BUNDLE_SOURCE}"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${DEVTOOLS_BYTECODE_DIR}"
    COMMAND "${QJSC_EXECUTABLE}"
            -m -s
            -M devtools:sys -M devtools:h2 -M devtools:npipe
            -N devtools_test_bundle
            -o "${DEVTOOLS_TEST_BUNDLE_SOURCE}"
            "${DEVTOOLS_TEST_BUNDLE_JS}"
    DEPENDS "${DEVTOOLS_TEST_BUNDLE_JS}" "${QJSC_EXECUTABLE}"
    VERBATIM
)

# vcpkg 的 nghttp2 没有导出 CMake 包，按头文件与库名查找。
find_path(NGHTTP2_INCLUDE_DIR NAMES nghttp2/nghttp2.h REQUIRED)
find_library(NGHTTP2_LIBRARY NAMES nghttp2 REQUIRED)
add_library(nghttp2::nghttp2 STATIC IMPORTED)
set_target_properties(nghttp2::nghttp2 PROPERTIES
    IMPORTED_LOCATION "${NGHTTP2_LIBRARY}"
    INTERFACE_INCLUDE_DIRECTORIES "${NGHTTP2_INCLUDE_DIR}"
)

set(DEVTOOLS_NATIVE_SRCS
    native/sys.cpp
    native/h2.cpp
    native/npipe.cpp
    native/npipe_win_nt.c
)
add_library(devtools_native STATIC ${DEVTOOLS_NATIVE_SRCS})
set_source_files_properties(native/npipe_win_nt.c PROPERTIES
    COMPILE_OPTIONS "-std=gnu11;-Wno-pedantic"
)
target_include_directories(devtools_native PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/native")
target_compile_options(devtools_native PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_link_libraries(devtools_native PUBLIC qjs nghttp2::nghttp2 Threads::Threads)

# 生成物是 C：qjsc 产出 const 数组，用 C 编译才能保持外部链接。
add_library(devtools_bundle OBJECT "${DEVTOOLS_BUNDLE_SOURCE}")
set_source_files_properties("${DEVTOOLS_BUNDLE_SOURCE}" PROPERTIES LANGUAGE C)
target_compile_options(devtools_bundle PRIVATE -w)

add_library(devtools_test_bundle OBJECT "${DEVTOOLS_TEST_BUNDLE_SOURCE}")
set_source_files_properties("${DEVTOOLS_TEST_BUNDLE_SOURCE}" PROPERTIES LANGUAGE C)
target_compile_options(devtools_test_bundle PRIVATE -w)

# 保留 .elf 后缀且不 strip，apelink 需要读符号再合成 Fat APE。
add_executable(devtools_bin native/main.cpp)
set_target_properties(devtools_bin PROPERTIES OUTPUT_NAME "devtools" SUFFIX ".elf")
target_compile_options(devtools_bin PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_compile_definitions(devtools_bin PRIVATE DEVTOOLS_BUNDLE_DATA=devtools_bundle DEVTOOLS_BUNDLE_SIZE=devtools_bundle_size)
target_link_libraries(devtools_bin PRIVATE devtools_native $<TARGET_OBJECTS:devtools_bundle>)

add_executable(devtools_tests native/main.cpp)
set_target_properties(devtools_tests PROPERTIES OUTPUT_NAME "devtools_tests" SUFFIX ".elf")
target_compile_options(devtools_tests PRIVATE -Wall -Wextra -Wpedantic -Werror)
target_compile_definitions(devtools_tests PRIVATE DEVTOOLS_BUNDLE_DATA=devtools_test_bundle DEVTOOLS_BUNDLE_SIZE=devtools_test_bundle_size)
target_link_libraries(devtools_tests PRIVATE devtools_native $<TARGET_OBJECTS:devtools_test_bundle>)
