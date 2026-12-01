# Shared Cosmopolitan Libc CMake toolchain definitions (chainloaded by vcpkg triplets).
# Expects COSMO_ARCH ("x86_64" or "aarch64") to be set by the per-arch toolchain file and
# COSMOCC_DIR to point to the unpacked cosmocc root.

if(NOT DEFINED COSMO_ARCH)
    message(FATAL_ERROR "COSMO_ARCH must be set before including cosmo-common.cmake")
endif()

if(NOT DEFINED COSMOCC_DIR OR "${COSMOCC_DIR}" STREQUAL "")
    set(COSMOCC_DIR "$ENV{COSMOCC_DIR}")
endif()
if("${COSMOCC_DIR}" STREQUAL "")
    message(FATAL_ERROR "COSMOCC_DIR must be set via cache variable or environment")
endif()

set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR "${COSMO_ARCH}")
set(CMAKE_CROSSCOMPILING TRUE)

set(CMAKE_C_COMPILER "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-cc")
set(CMAKE_CXX_COMPILER "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-c++")
set(CMAKE_ASM_COMPILER "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-cc")
set(CMAKE_AR "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-ar" CACHE FILEPATH "")
set(CMAKE_RANLIB "${COSMOCC_DIR}/bin/${COSMO_ARCH}-linux-cosmo-ranlib" CACHE FILEPATH "")
set(CMAKE_STRIP "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-strip" CACHE FILEPATH "")
set(CMAKE_OBJCOPY "${COSMOCC_DIR}/bin/${COSMO_ARCH}-unknown-cosmo-objcopy" CACHE FILEPATH "")

set(CMAKE_C_OUTPUT_EXTENSION ".o")
set(CMAKE_CXX_OUTPUT_EXTENSION ".o")
set(CMAKE_ASM_OUTPUT_EXTENSION ".o")

set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(CMAKE_SKIP_RPATH ON CACHE BOOL "" FORCE)
set(CMAKE_POSITION_INDEPENDENT_CODE OFF CACHE BOOL "" FORCE)

# Cosmopolitan provides POSIX pthreads directly in libcosmo; help FindThreads succeed under Generic.
set(THREADS_PREFER_PTHREAD_FLAG OFF)
set(CMAKE_THREAD_LIBS_INIT "" CACHE STRING "")
set(CMAKE_HAVE_THREADS_LIBRARY 1 CACHE BOOL "")
set(CMAKE_USE_WIN32_THREADS_INIT 0 CACHE BOOL "")
set(CMAKE_USE_PTHREADS_INIT 1 CACHE BOOL "")

set(_cosmo_common_flags "-Os -ffunction-sections -fdata-sections -fno-record-gcc-switches")
if(NOT "$ENV{ROSETTA_REPO_ROOT}" STREQUAL "")
    string(APPEND _cosmo_common_flags " -ffile-prefix-map=$ENV{ROSETTA_REPO_ROOT}=.")
    string(APPEND _cosmo_common_flags " -fdebug-prefix-map=$ENV{ROSETTA_REPO_ROOT}=.")
endif()
string(APPEND _cosmo_common_flags " -ffile-prefix-map=${COSMOCC_DIR}=/cosmocc")
string(APPEND _cosmo_common_flags " -fdebug-prefix-map=${COSMOCC_DIR}=/cosmocc")

set(CMAKE_C_FLAGS_INIT "${_cosmo_common_flags}")
set(CMAKE_CXX_FLAGS_INIT "${_cosmo_common_flags}")
set(CMAKE_EXE_LINKER_FLAGS_INIT "-Wl,--gc-sections -Wl,--build-id=none")

set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
