cmake_minimum_required(VERSION 3.22.1)

foreach(var IN ITEMS BAZEL NDK_LLVM_ROOT RUSTC WINSYS_GFXSTREAM_MODULE WINSYS_GUEST_SYSROOT WINSYS_OUTPUT_DIR)
    if(NOT DEFINED ${var} OR "${${var}}" STREQUAL "")
        message(FATAL_ERROR "prepare-toolchain.cmake requires -D${var}=...")
    endif()
endforeach()

file(REAL_PATH "${NDK_LLVM_ROOT}" NDK_LLVM_ROOT)
file(REAL_PATH "${WINSYS_GUEST_SYSROOT}" WINSYS_GUEST_SYSROOT)
set(WINSYS_LLVM_BIN "${NDK_LLVM_ROOT}/bin")

foreach(tool IN ITEMS clang clang++ ld.lld llvm-ar llvm-ranlib llvm-strip llvm-readelf llvm-nm)
    if(NOT EXISTS "${WINSYS_LLVM_BIN}/${tool}")
        message(FATAL_ERROR "Missing NDK LLVM tool ${WINSYS_LLVM_BIN}/${tool}")
    endif()
endforeach()

execute_process(
    COMMAND "${WINSYS_LLVM_BIN}/clang" --version
    OUTPUT_VARIABLE clang_ver_out
    COMMAND_ERROR_IS_FATAL ANY
)
if(NOT clang_ver_out MATCHES "clang version ([0-9]+)\\.([0-9]+)\\.([0-9]+)")
    message(FATAL_ERROR "Unable to parse NDK clang version from:\n${clang_ver_out}")
endif()
set(WINSYS_LLVM_MAJOR "${CMAKE_MATCH_1}")
set(WINSYS_LLVM_VERSION "${CMAKE_MATCH_1}.${CMAKE_MATCH_2}.${CMAKE_MATCH_3}")

# Build a lightweight symlink root around NDK LLVM so Bazel's toolchains_llvm finds
# clang-cpp (aliased to clang) and macOS /usr/bin/libtool without modifying the NDK.
set(WINSYS_TOOLCHAIN_ROOT "${WINSYS_OUTPUT_DIR}/ndk-llvm")
file(REMOVE_RECURSE "${WINSYS_TOOLCHAIN_ROOT}")
file(MAKE_DIRECTORY "${WINSYS_TOOLCHAIN_ROOT}/bin")
file(CREATE_LINK "${NDK_LLVM_ROOT}/lib" "${WINSYS_TOOLCHAIN_ROOT}/lib" SYMBOLIC)
foreach(tool IN ITEMS
    clang clang++ ld.lld ld64.lld llvm-ar llvm-ranlib llvm-nm llvm-objcopy llvm-objdump
    llvm-strip llvm-readelf llvm-dwp llvm-profdata llvm-cov clang-format clang-tidy clangd)
    if(EXISTS "${WINSYS_LLVM_BIN}/${tool}")
        file(CREATE_LINK "${WINSYS_LLVM_BIN}/${tool}" "${WINSYS_TOOLCHAIN_ROOT}/bin/${tool}" SYMBOLIC)
    endif()
endforeach()
if(NOT EXISTS "${WINSYS_TOOLCHAIN_ROOT}/bin/clang-cpp")
    file(CREATE_LINK "${WINSYS_LLVM_BIN}/clang" "${WINSYS_TOOLCHAIN_ROOT}/bin/clang-cpp" SYMBOLIC)
endif()
if(APPLE AND EXISTS "/usr/bin/libtool" AND NOT EXISTS "${WINSYS_TOOLCHAIN_ROOT}/bin/libtool")
    file(CREATE_LINK "/usr/bin/libtool" "${WINSYS_TOOLCHAIN_ROOT}/bin/libtool" SYMBOLIC)
endif()

# Expose the repo-pinned rustup sysroot to Bazel's rules_rust so gfxstream's Rust
# targets reuse the already-installed rustc + aarch64-unknown-linux-gnu stdlib.
execute_process(
    COMMAND "${RUSTC}" --print sysroot
    OUTPUT_VARIABLE rust_sysroot
    OUTPUT_STRIP_TRAILING_WHITESPACE
    COMMAND_ERROR_IS_FATAL ANY
)
file(REAL_PATH "${rust_sysroot}" rust_sysroot)
execute_process(
    COMMAND "${RUSTC}" -vV
    OUTPUT_VARIABLE rust_vv
    COMMAND_ERROR_IS_FATAL ANY
)
if(NOT rust_vv MATCHES "host: ([^ \r\n]+)")
    message(FATAL_ERROR "Unable to parse rustc host triple from:\n${rust_vv}")
endif()
set(rust_host "${CMAKE_MATCH_1}")
if(NOT rust_vv MATCHES "release: ([^ \r\n]+)")
    message(FATAL_ERROR "Unable to parse rustc version from:\n${rust_vv}")
endif()
set(rust_ver "${CMAKE_MATCH_1}")
if(NOT EXISTS "${rust_sysroot}/lib/rustlib/aarch64-unknown-linux-gnu/lib")
    message(FATAL_ERROR "Rust target aarch64-unknown-linux-gnu is missing in ${rust_sysroot}")
endif()

if(rust_host MATCHES "^aarch64-")
    set(rust_host_cpu "@platforms//cpu:aarch64")
elseif(rust_host MATCHES "^x86_64-")
    set(rust_host_cpu "@platforms//cpu:x86_64")
else()
    message(FATAL_ERROR "Unsupported Rust host CPU triple: ${rust_host}")
endif()
if(rust_host MATCHES "-apple-darwin$")
    set(rust_host_os "@platforms//os:osx")
    set(rust_host_dylib_ext ".dylib")
    set(rust_host_linkflags "\"-lSystem\", \"-lresolv\"")
elseif(rust_host MATCHES "-linux-")
    set(rust_host_os "@platforms//os:linux")
    set(rust_host_dylib_ext ".so")
    set(rust_host_linkflags "\"-ldl\", \"-lpthread\"")
else()
    message(FATAL_ERROR "Unsupported Rust host OS triple: ${rust_host}")
endif()

set(rust_repo_dir "${WINSYS_OUTPUT_DIR}/rust-toolchain")
file(REMOVE_RECURSE "${rust_repo_dir}")
file(MAKE_DIRECTORY "${rust_repo_dir}")
file(WRITE "${rust_repo_dir}/REPO.bazel" "")
file(WRITE "${rust_repo_dir}/rules_rust++rust_host_tools+rust_host_tools" "")
file(CREATE_LINK "${rust_sysroot}/bin" "${rust_repo_dir}/bin" SYMBOLIC)
file(CREATE_LINK "${rust_sysroot}/lib" "${rust_repo_dir}/lib" SYMBOLIC)

set(rust_build "load(\"@rules_rust//rust:toolchain.bzl\", \"rust_stdlib_filegroup\", \"rust_toolchain\")

package(default_visibility = [\"//visibility:public\"])

exports_files([\"bin/cargo\", \"bin/rustc\", \"rules_rust++rust_host_tools+rust_host_tools\"])

filegroup(name = \"rustc\", srcs = [\"bin/rustc\"])
filegroup(name = \"cargo\", srcs = [\"bin/cargo\"])
filegroup(name = \"rustdoc\", srcs = [\"bin/rustdoc\"])
filegroup(name = \"clippy_driver_bin\", srcs = [\"bin/clippy-driver\"])
filegroup(name = \"cargo_clippy_bin\", srcs = [\"bin/cargo-clippy\"])
filegroup(name = \"rustfmt_bin\", srcs = [\"bin/rustfmt\"])
filegroup(
    name = \"rustc_lib\",
    srcs = glob(
        [
            \"lib/*${rust_host_dylib_ext}*\",
            \"lib/rustlib/${rust_host}/codegen-backends/*${rust_host_dylib_ext}\",
            \"lib/rustlib/${rust_host}/lib/*${rust_host_dylib_ext}*\",
            \"lib/rustlib/${rust_host}/lib/*.rmeta\",
        ],
        allow_empty = True,
    ),
)

rust_stdlib_filegroup(
    name = \"rust_std-aarch64-unknown-linux-gnu\",
    srcs = glob(
        [
            \"lib/rustlib/aarch64-unknown-linux-gnu/lib/*.rlib\",
            \"lib/rustlib/aarch64-unknown-linux-gnu/lib/*.rmeta\",
            \"lib/rustlib/aarch64-unknown-linux-gnu/lib/*.so*\",
            \"lib/rustlib/aarch64-unknown-linux-gnu/lib/*.a\",
            \"lib/rustlib/aarch64-unknown-linux-gnu/lib/self-contained/**\",
        ],
        allow_empty = True,
    ),
)

rust_toolchain(
    name = \"rust_toolchain_linux_aarch64\",
    rust_doc = \":rustdoc\",
    rust_std = \":rust_std-aarch64-unknown-linux-gnu\",
    rustc = \":rustc\",
    rustfmt = \":rustfmt_bin\",
    cargo = \":cargo\",
    clippy_driver = \":clippy_driver_bin\",
    cargo_clippy = \":cargo_clippy_bin\",
    rustc_lib = \":rustc_lib\",
    binary_ext = \"\",
    staticlib_ext = \".a\",
    dylib_ext = \".so\",
    stdlib_linkflags = [\"-ldl\", \"-lpthread\"],
    default_edition = \"2021\",
    exec_triple = \"${rust_host}\",
    target_triple = \"aarch64-unknown-linux-gnu\",
    tags = [\"rust_version=${rust_ver}\"],
)

toolchain(
    name = \"toolchain_linux_aarch64\",
    exec_compatible_with = [\"${rust_host_cpu}\", \"${rust_host_os}\"],
    target_compatible_with = [\"@platforms//cpu:aarch64\", \"@platforms//os:linux\"],
    toolchain = \":rust_toolchain_linux_aarch64\",
    toolchain_type = \"@rules_rust//rust:toolchain_type\",
)
")
if(NOT rust_host STREQUAL "aarch64-unknown-linux-gnu")
    string(APPEND rust_build "
rust_stdlib_filegroup(
    name = \"rust_std-${rust_host}\",
    srcs = glob(
        [
            \"lib/rustlib/${rust_host}/lib/*.rlib\",
            \"lib/rustlib/${rust_host}/lib/*.rmeta\",
            \"lib/rustlib/${rust_host}/lib/*${rust_host_dylib_ext}*\",
            \"lib/rustlib/${rust_host}/lib/*.a\",
            \"lib/rustlib/${rust_host}/lib/self-contained/**\",
        ],
        allow_empty = True,
    ),
)

rust_toolchain(
    name = \"rust_toolchain_host\",
    rust_doc = \":rustdoc\",
    rust_std = \":rust_std-${rust_host}\",
    rustc = \":rustc\",
    rustfmt = \":rustfmt_bin\",
    cargo = \":cargo\",
    clippy_driver = \":clippy_driver_bin\",
    cargo_clippy = \":cargo_clippy_bin\",
    rustc_lib = \":rustc_lib\",
    binary_ext = \"\",
    staticlib_ext = \".a\",
    dylib_ext = \"${rust_host_dylib_ext}\",
    stdlib_linkflags = [${rust_host_linkflags}],
    default_edition = \"2021\",
    exec_triple = \"${rust_host}\",
    target_triple = \"${rust_host}\",
    tags = [\"rust_version=${rust_ver}\"],
)

toolchain(
    name = \"toolchain_host\",
    exec_compatible_with = [\"${rust_host_cpu}\", \"${rust_host_os}\"],
    target_compatible_with = [\"${rust_host_cpu}\", \"${rust_host_os}\"],
    toolchain = \":rust_toolchain_host\",
    toolchain_type = \"@rules_rust//rust:toolchain_type\",
)
")
endif()
file(WRITE "${rust_repo_dir}/BUILD.bazel" "${rust_build}")

file(STRINGS "${WINSYS_GFXSTREAM_MODULE}" toolchains_llvm_dependency
    REGEX "^bazel_dep\\(name = \"toolchains_llvm\",")
if(NOT toolchains_llvm_dependency)
    message(FATAL_ERROR "Missing toolchains_llvm dependency in ${WINSYS_GFXSTREAM_MODULE}")
endif()

set(llvm_module_dir "${WINSYS_OUTPUT_DIR}/llvm-module")
file(MAKE_DIRECTORY "${llvm_module_dir}")
configure_file("${CMAKE_CURRENT_LIST_DIR}/llvm-module.in" "${llvm_module_dir}/MODULE.bazel" @ONLY)
file(WRITE "${llvm_module_dir}/BUILD.bazel" "")

execute_process(
    COMMAND "${BAZEL}" query --lockfile_mode=off --noshow_progress --output=location
        @llvm_toolchain//:cc-toolchain-aarch64-linux
    WORKING_DIRECTORY "${llvm_module_dir}"
    OUTPUT_VARIABLE toolchain_loc
    OUTPUT_STRIP_TRAILING_WHITESPACE
    COMMAND_ERROR_IS_FATAL ANY
)
if(NOT toolchain_loc MATCHES "^(.+)/BUILD(\\.bazel)?:[0-9]+:")
    message(FATAL_ERROR "Unexpected llvm_toolchain repository location: ${toolchain_loc}")
endif()
set(WINSYS_LLVM_TOOLCHAIN_REPO "${CMAKE_MATCH_1}")
get_filename_component(WINSYS_LLVM_TOOLCHAIN_NAME "${WINSYS_LLVM_TOOLCHAIN_REPO}" NAME)

configure_file(
    "${CMAKE_CURRENT_LIST_DIR}/aarch64-linux-gnu.cmake.in"
    "${WINSYS_OUTPUT_DIR}/aarch64-linux-gnu.cmake"
    @ONLY
)

set(cargo_cc "${WINSYS_OUTPUT_DIR}/cargo-cc.sh")
file(WRITE "${cargo_cc}"
"#!/bin/sh
exec \"${WINSYS_LLVM_BIN}/clang\" \\
  --target=aarch64-unknown-linux-gnu \\
  --sysroot=\"${WINSYS_GUEST_SYSROOT}\" \\
  -fuse-ld=lld \\
  --ld-path=\"${WINSYS_LLVM_BIN}/ld.lld\" \\
  -L\"${WINSYS_GUEST_SYSROOT}/usr/lib/llvm-18/lib\" \\
  -Wl,-rpath-link,\"${WINSYS_GUEST_SYSROOT}/usr/lib/llvm-18/lib\" \\
  -Wl,-rpath-link,\"${WINSYS_GUEST_SYSROOT}/usr/lib/aarch64-linux-gnu\" \\
  \"$@\"
")
file(CHMOD "${cargo_cc}" PERMISSIONS OWNER_READ OWNER_WRITE OWNER_EXECUTE GROUP_READ GROUP_EXECUTE WORLD_READ WORLD_EXECUTE)

set(cargo_cxx "${WINSYS_OUTPUT_DIR}/cargo-cxx.sh")
file(WRITE "${cargo_cxx}"
"#!/bin/sh
exec \"${WINSYS_LLVM_BIN}/clang++\" \\
  --target=aarch64-unknown-linux-gnu \\
  --sysroot=\"${WINSYS_GUEST_SYSROOT}\" \\
  -nostdinc++ \\
  -isystem \"${WINSYS_GUEST_SYSROOT}/usr/lib/llvm-18/include/c++/v1\" \\
  \"$@\"
")
file(CHMOD "${cargo_cxx}" PERMISSIONS OWNER_READ OWNER_WRITE OWNER_EXECUTE GROUP_READ GROUP_EXECUTE WORLD_READ WORLD_EXECUTE)

file(WRITE "${WINSYS_OUTPUT_DIR}/guest-toolchain.cmake"
"set(WINSYS_GUEST_SYSROOT \"${WINSYS_GUEST_SYSROOT}\")
set(WINSYS_GUEST_TOOLCHAIN_FILE \"${WINSYS_OUTPUT_DIR}/aarch64-linux-gnu.cmake\")
set(WINSYS_LLVM_TOOLCHAIN_NAME \"${WINSYS_LLVM_TOOLCHAIN_NAME}\")
set(WINSYS_LLVM_TOOLCHAIN_REPO \"${WINSYS_LLVM_TOOLCHAIN_REPO}\")
set(WINSYS_RUST_TOOLCHAIN_REPO \"${rust_repo_dir}\")
set(WINSYS_LLVM_BIN \"${WINSYS_LLVM_BIN}\")
set(WINSYS_CARGO_LINKER \"${cargo_cc}\")
set(WINSYS_CARGO_CXX \"${cargo_cxx}\")
set(WINSYS_CARGO_AR \"${WINSYS_LLVM_BIN}/llvm-ar\")
set(WINSYS_STRIP_BIN \"${WINSYS_LLVM_BIN}/llvm-strip\")
set(WINSYS_READELF_BIN \"${WINSYS_LLVM_BIN}/llvm-readelf\")
set(WINSYS_NM_BIN \"${WINSYS_LLVM_BIN}/llvm-nm\")
set(WINSYS_LLD_BIN \"${WINSYS_LLVM_BIN}/ld.lld\")
")
