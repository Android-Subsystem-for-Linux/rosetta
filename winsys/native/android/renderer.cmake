if(NOT CMAKE_ANDROID_ARCH_ABI STREQUAL "arm64-v8a")
    message(FATAL_ERROR "winsys Android renderer requires arm64-v8a, got ${CMAKE_ANDROID_ARCH_ABI}")
endif()
if(NOT ANDROID_PLATFORM MATCHES "^android-([0-9]+)$")
    message(FATAL_ERROR "Expected a numeric NDK ANDROID_PLATFORM, got ${ANDROID_PLATFORM}")
endif()
set(winsys_android_api "${CMAKE_MATCH_1}")
if(winsys_android_api LESS 26)
    message(FATAL_ERROR "Android hardware buffers require API 26 or later, got ${winsys_android_api}")
endif()
include("${CMAKE_CURRENT_LIST_DIR}/../archives.cmake")
winsys_gfxstream_source(gfx)
find_program(BAZEL NAMES bazelisk bazel REQUIRED)

# The upstream MODULE uses the NDK rule's default API. Generate its official
# SDK repository with the Android toolchain's actual minSdk, including its link stubs.
file(STRINGS "${gfx}/MODULE.bazel" ndk_dependency REGEX "^bazel_dep\\(name = \"rules_android_ndk\",")
set(ndk_config "${CMAKE_CURRENT_BINARY_DIR}/ndk-${winsys_android_api}")
file(MAKE_DIRECTORY "${ndk_config}")
configure_file("${CMAKE_CURRENT_LIST_DIR}/ndk-module.in" "${ndk_config}/MODULE.bazel" @ONLY)
set(bazel_env "${CMAKE_COMMAND}" -E env "ANDROID_NDK_HOME=${ANDROID_NDK}")
execute_process(COMMAND ${bazel_env} "${BAZEL}" query --lockfile_mode=off --noshow_progress
    --output=location @androidndk//:cpufeatures WORKING_DIRECTORY "${ndk_config}"
    OUTPUT_VARIABLE location OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
if(NOT location MATCHES "^(.+)/BUILD(\\.bazel)?:[0-9]+:")
    message(FATAL_ERROR "Unexpected Android NDK repository location: ${location}")
endif()
set(ndk_repo "${CMAKE_MATCH_1}")
get_filename_component(ndk_repo_name "${ndk_repo}" NAME)
set(flags --config=android_arm64 "--override_repository=${ndk_repo_name}=${ndk_repo}"
    --lockfile_mode=off "--symlink_prefix=${CMAKE_CURRENT_BINARY_DIR}/bazel-")
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    list(APPEND flags --compilation_mode=dbg)
else()
    list(APPEND flags --compilation_mode=opt)
endif()

if(winsys_android_api LESS 28)
    find_program(CARGO cargo REQUIRED)
    set(package "${CMAKE_CURRENT_BINARY_DIR}/bionic26")
    set(archive "${package}/libwinsys_bionic26.a")
    file(MAKE_DIRECTORY "${package}")
    add_custom_command(OUTPUT "${archive}"
        COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${CMAKE_CURRENT_BINARY_DIR}/cargo"
            "${CARGO}" rustc --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml" -p winsys
            --locked --release --target aarch64-linux-android --features bionic26 --lib --
            "--emit=obj=${package}/aligned_alloc.o" -Clto=off -Cembed-bitcode=no -Crelocation-model=pic
        COMMAND "${CMAKE_AR}" rcs "${archive}" "${package}/aligned_alloc.o"
        DEPENDS src/bionic26.rs src/lib.rs Cargo.toml ../Cargo.toml ../Cargo.lock VERBATIM)
    # These are the two unmodified translation units that call the C11 function.
    list(APPEND flags "--per_file_copt=(heap_memory|vk_common_operations)\\.cpp$@-D__ANDROID_UNAVAILABLE_SYMBOLS_ARE_WEAK__")
endif()

get_filename_component(ndk_bin "${CMAKE_AR}" DIRECTORY)
set(renderer "${CMAKE_CURRENT_BINARY_DIR}/libgfxstream_backend.so")
configure_file("${CMAKE_CURRENT_LIST_DIR}/link.cmake.in" "${CMAKE_CURRENT_BINARY_DIR}/link-renderer.cmake" @ONLY)
add_custom_command(OUTPUT "${renderer}"
    COMMAND "${CMAKE_COMMAND}" -P "${CMAKE_CURRENT_BINARY_DIR}/link-renderer.cmake"
    DEPENDS ${archive} "${CMAKE_CURRENT_BINARY_DIR}/link-renderer.cmake" "${ndk_config}/MODULE.bazel"
    WORKING_DIRECTORY "${gfx}" VERBATIM)
add_custom_target(winsys-android-renderer ALL DEPENDS "${renderer}")
install(FILES "${renderer}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
