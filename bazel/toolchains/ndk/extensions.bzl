"""Single-source Android NDK + SDK Bzlmod extension (`@ndk_tools` + lazy `@ndk_tools_linux_x86_64`).

Resolves exact-version Android NDK (`ndkVersion`) and SDK CMake (`cmakeVersion`) pinned in
`android/gradle.properties`:
- `@ndk_tools` (`local = True`): local host NDK/SDK for default `:local` builds on macOS, Linux,
  and Windows (zero extra download, zero standalone LLVM/Python/CMake download).
- `@ndk_tools_linux_x86_64` (lazy): Linux x86_64 NDK LLVM/sysroot used strictly when `:rbe`
  execution is selected (`--config=rbe`). On Linux x86_64 hosts with matching local NDK it symlinks
  locally with zero download; on macOS/Windows/Linux-arm64 hosts it downloads the official archive
  resolved from Google's `repository2-3.xml`, verifies SHA-1, and extracts only the slim subset.
"""

_ANDROID_SDK_REPO_XML = "https://dl.google.com/android/repository/repository2-3.xml"
_ANDROID_SDK_REPO_BASE = "https://dl.google.com/android/repository/"

def _parse_properties(content):
    props = {}
    for raw in content.splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("!"):
            continue
        sep = line.find("=")
        if sep < 0:
            continue
        key = line[:sep].strip()
        val = line[sep + 1:].strip().replace("\\:", ":").replace("\\\\", "\\")
        props[key] = val
    return props

def _read_optional_file(rctx, ws_root, rel_paths):
    for rel in rel_paths:
        p = ws_root.get_child(rel)
        rctx.watch(p)
        if p.exists:
            return rctx.read(p)
    return None

def _resolve_sdk_dir(rctx, ws_root):
    env_sdk = rctx.os.environ.get("ANDROID_HOME", "").strip() or rctx.os.environ.get("ANDROID_SDK_ROOT", "").strip()
    if env_sdk:
        p = rctx.path(env_sdk)
        if p.exists:
            return str(p)

    local_props_txt = _read_optional_file(rctx, ws_root, ["local.properties", "android/local.properties"])
    if local_props_txt:
        sdk_dir = _parse_properties(local_props_txt).get("sdk.dir", "").strip()
        if sdk_dir:
            p = rctx.path(sdk_dir)
            if p.exists:
                return str(p)
    return ""

def _try_resolve_ndk_dir(rctx, sdk_dir, ndk_version):
    env_ndk = rctx.os.environ.get("ANDROID_NDK_HOME", "").strip()
    if env_ndk:
        p = rctx.path(env_ndk)
        if p.exists:
            sp = p.get_child("source.properties")
            if sp.exists:
                props = _parse_properties(rctx.read(sp))
                rev = props.get("Pkg.Revision", "")
                if not rev or rev == ndk_version:
                    return str(p)
            else:
                return str(p)

    if sdk_dir:
        cand = rctx.path(sdk_dir).get_child("ndk").get_child(ndk_version)
        if cand.exists:
            return str(cand)
    return ""

def _resolve_ndk_dir(rctx, sdk_dir, ndk_version):
    found = _try_resolve_ndk_dir(rctx, sdk_dir, ndk_version)
    if found:
        return found
    fail(
        "Unable to locate Android NDK {ver}. Set ANDROID_NDK_HOME, ANDROID_HOME, or sdk.dir in local.properties."
            .format(ver = ndk_version),
    )

def _resolve_sdk_cmake_bin(rctx, sdk_dir, ndk_dir, cmake_version):
    candidates = []
    if sdk_dir:
        candidates.append(rctx.path(sdk_dir).get_child("cmake").get_child(cmake_version).get_child("bin"))
    inferred_sdk = rctx.path(ndk_dir).dirname.dirname
    candidates.append(inferred_sdk.get_child("cmake").get_child(cmake_version).get_child("bin"))

    for cand in candidates:
        if cand.exists:
            return str(cand)

    fail(
        "Unable to locate Android SDK CMake {ver} (provides ninja/cmake/ctest). Install sdk;cmake;{ver}."
            .format(ver = cmake_version),
    )

def _find_linux_libclang(prebuilt):
    for subdir in ("lib", "lib64"):
        d = prebuilt.get_child(subdir)
        if not d.exists:
            continue
        exact = d.get_child("libclang.so")
        if exact.exists:
            return "prebuilt/{}/libclang.so".format(subdir)
        for entry in d.readdir():
            n = entry.basename
            if n.startswith("libclang.so."):
                return "prebuilt/{}/{}".format(subdir, n)
    fail("Android NDK missing libclang shared library under {}".format(prebuilt))

def _render_common_ndk_build(
        exe,
        libclang_rel,
        is_windows_bzl,
        prebuilt_abs,
        config_bzl,
        tools_bzl,
        winsys_sysroot,
        musl_sysroot,
        x86_64_sysroot):
    return """load("@rules_cc//cc:defs.bzl", "cc_import", "cc_toolchain")
load("{config_bzl}", "ndk_llvm_cc_toolchain_config")
load("{tools_bzl}", "ndk_tools_toolchain")

package(default_visibility = ["//visibility:public"])

_LLVM_RUNTIME_LIB_EXCLUDES = [
    "prebuilt/lib/clang/**",
    "prebuilt/lib/aarch64-unknown-linux-musl/**",
    "prebuilt/lib/arm-unknown-linux-musleabihf/**",
    "prebuilt/lib/i386-unknown-linux-gnu/**",
    "prebuilt/lib/i686-unknown-linux-musl/**",
    "prebuilt/lib/i686-w64-windows-gnu/**",
    "prebuilt/lib/x86_64-unknown-linux-musl/**",
    "prebuilt/lib/x86_64-w64-windows-gnu/**",
    "prebuilt/lib/libear/**",
    "prebuilt/lib/libscanbuild/**",
    "prebuilt/lib/python3/**",
    "prebuilt/lib/python3.*/**",
    "prebuilt/lib/liblldb*",
    "prebuilt/lib/libclang*",
    "prebuilt/lib/libClangd*",
    "prebuilt/lib/libpython*",
    "prebuilt/lib/LLVMPolly*",
    "prebuilt/lib/libsimpleperf*",
    "prebuilt/lib64/clang/**",
    "prebuilt/lib64/libear/**",
    "prebuilt/lib64/libscanbuild/**",
    "prebuilt/lib64/python3/**",
    "prebuilt/lib64/python3.*/**",
    "prebuilt/lib64/liblldb*",
    "prebuilt/lib64/libclang*",
    "prebuilt/lib64/libClangd*",
    "prebuilt/lib64/libpython*",
    "prebuilt/lib64/LLVMPolly*",
    "prebuilt/lib64/libsimpleperf*",
]

_UNUSED_SYSROOT_EXCLUDES = [
    "prebuilt/sysroot/usr/lib/arm-linux-androideabi/**",
    "prebuilt/sysroot/usr/lib/i686-linux-android/**",
    "prebuilt/sysroot/usr/lib/x86_64-linux-android/**",
    "prebuilt/sysroot/usr/lib/riscv64-linux-android/**",
] + [
    "prebuilt/sysroot/usr/lib/aarch64-linux-android/" + str(api) + "/**"
    for api in range(21, 40)
    if api != 26
]

_UNUSED_LLVM_TOOL_EXCLUDES = [
    "prebuilt/musl/**",
    "prebuilt/python3/**",
    "prebuilt/sysroot/**",
    "prebuilt/bin/clang-check*",
    "prebuilt/bin/clang-tidy*",
    "prebuilt/bin/clangd*",
    "prebuilt/bin/clang-scan-deps*",
    "prebuilt/bin/clang-cl*",
    "prebuilt/bin/git-clang-format*",
    "prebuilt/bin/llvm-bolt*",
    "prebuilt/bin/perf2bolt*",
    "prebuilt/bin/merge-fdata*",
    "prebuilt/bin/dsymutil*",
    "prebuilt/bin/llvm-dwp*",
    "prebuilt/bin/llvm-dwarfdump*",
    "prebuilt/bin/llvm-cfi-verify*",
    "prebuilt/bin/sancov*",
    "prebuilt/bin/sanstats*",
    "prebuilt/bin/llvm-ml*",
    "prebuilt/bin/llvm-lipo*",
    "prebuilt/bin/llvm-profdata*",
    "prebuilt/bin/llvm-cov*",
    "prebuilt/bin/llvm-cxxfilt*",
    "prebuilt/bin/llvm-dis*",
    "prebuilt/bin/llvm-as*",
    "prebuilt/bin/llvm-ifs*",
    "prebuilt/bin/llvm-link*",
    "prebuilt/bin/llvm-mca*",
    "prebuilt/bin/llvm-modextract*",
    "prebuilt/bin/llvm-rc*",
    "prebuilt/bin/llvm-lib*",
    "prebuilt/bin/llvm-dlltool*",
    "prebuilt/bin/llvm-size*",
    "prebuilt/bin/llvm-strings*",
    "prebuilt/bin/llvm-symbolizer*",
    "prebuilt/bin/llvm-windres*",
    "prebuilt/bin/llvm-addr2line*",
    "prebuilt/bin/llvm-config*",
    "prebuilt/bin/lldb*",
    "prebuilt/bin/wasm-ld*",
    "prebuilt/bin/ld64.lld*",
    "prebuilt/bin/lld-link*",
    "prebuilt/bin/yasm*",
    "prebuilt/bin/scan-build*",
    "prebuilt/bin/scan-view*",
    "prebuilt/bin/*-linux-android*-clang*",
    "prebuilt/bin/*-linux-androideabi*-clang*",
    "prebuilt/lib/aarch64-unknown-linux-musl/**",
    "prebuilt/lib/arm-unknown-linux-musleabihf/**",
    "prebuilt/lib/i386-unknown-linux-gnu/**",
    "prebuilt/lib/i686-unknown-linux-musl/**",
    "prebuilt/lib/i686-w64-windows-gnu/**",
    "prebuilt/lib/x86_64-unknown-linux-musl/**",
    "prebuilt/lib/x86_64-w64-windows-gnu/**",
    "prebuilt/lib/libear/**",
    "prebuilt/lib/libscanbuild/**",
    "prebuilt/lib/python3/**",
    "prebuilt/lib/python3.*/**",
    "prebuilt/lib/liblldb*",
    "prebuilt/lib/libclang*",
    "prebuilt/lib/libClangd*",
    "prebuilt/lib/libpython*",
    "prebuilt/lib/LLVMPolly*",
    "prebuilt/lib/libsimpleperf*",
    "prebuilt/lib64/libear/**",
    "prebuilt/lib64/libscanbuild/**",
    "prebuilt/lib64/python3/**",
    "prebuilt/lib64/python3.*/**",
    "prebuilt/lib64/liblldb*",
    "prebuilt/lib64/libclang*",
    "prebuilt/lib64/libClangd*",
    "prebuilt/lib64/libpython*",
    "prebuilt/lib64/LLVMPolly*",
    "prebuilt/lib64/libsimpleperf*",
    "prebuilt/lib/clang/*/lib/linux/arm/**",
    "prebuilt/lib/clang/*/lib/linux/i386/**",
    "prebuilt/lib/clang/*/lib/linux/riscv64/**",
    "prebuilt/lib/clang/*/lib/linux/*-arm-*",
    "prebuilt/lib/clang/*/lib/linux/*-i686-*",
    "prebuilt/lib/clang/*/lib/linux/*-riscv64-*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.asan*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.tsan*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.hwasan*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.lsan*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.ubsan*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.fuzzer*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.profile*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.xray*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.orc*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.scudo*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.cfi*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.stats*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.safestack*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.dd*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.memprof*",
    "prebuilt/lib/clang/*/lib/linux/**/libclang_rt.ctx_profile*",
    "prebuilt/lib/clang/*/lib/linux/**/lldb-server*",
    "prebuilt/lib/clang/*/lib/linux/**/libFuzzer*",
    "prebuilt/lib/clang/*/lib/linux/**/libomp*",
    "prebuilt/lib64/clang/*/lib/linux/arm/**",
    "prebuilt/lib64/clang/*/lib/linux/i386/**",
    "prebuilt/lib64/clang/*/lib/linux/riscv64/**",
    "prebuilt/lib64/clang/*/lib/linux/*-arm-*",
    "prebuilt/lib64/clang/*/lib/linux/*-i686-*",
    "prebuilt/lib64/clang/*/lib/linux/*-riscv64-*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.asan*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.tsan*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.hwasan*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.lsan*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.ubsan*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.fuzzer*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.profile*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.xray*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.orc*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.scudo*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.cfi*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.stats*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.safestack*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.dd*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.memprof*",
    "prebuilt/lib64/clang/*/lib/linux/**/libclang_rt.ctx_profile*",
    "prebuilt/lib64/clang/*/lib/linux/**/lldb-server*",
    "prebuilt/lib64/clang/*/lib/linux/**/libFuzzer*",
    "prebuilt/lib64/clang/*/lib/linux/**/libomp*",
]

filegroup(name = "clang", srcs = ["prebuilt/bin/clang{exe}"])
filegroup(name = "clangxx", srcs = ["prebuilt/bin/clang++{exe}"])
filegroup(name = "llvm_ar", srcs = ["prebuilt/bin/llvm-ar{exe}"])
filegroup(name = "llvm_objcopy", srcs = ["prebuilt/bin/llvm-objcopy{exe}"])
filegroup(name = "llvm_objdump", srcs = ["prebuilt/bin/llvm-objdump{exe}"])
filegroup(name = "llvm_readelf", srcs = ["prebuilt/bin/llvm-readelf{exe}"])
filegroup(name = "llvm_nm", srcs = ["prebuilt/bin/llvm-nm{exe}"])
filegroup(name = "llvm_strip", srcs = ["prebuilt/bin/llvm-strip{exe}"])
filegroup(name = "clang_format", srcs = ["prebuilt/bin/clang-format{exe}"])
filegroup(name = "lld", srcs = ["prebuilt/bin/ld.lld{exe}"])
filegroup(name = "libclang_files", srcs = ["{libclang_rel}"])
filegroup(
    name = "llvm_runtime_libs",
    srcs = glob(
        ["prebuilt/lib/**", "prebuilt/lib64/**"],
        exclude = _LLVM_RUNTIME_LIB_EXCLUDES,
        allow_empty = True,
    ),
)
filegroup(
    name = "libclang_runtime_files",
    srcs = [
        ":libclang_files",
        ":llvm_runtime_libs",
    ] + glob(
        ["prebuilt/lib/clang/*/include/**", "prebuilt/lib64/clang/*/include/**"],
        allow_empty = True,
    ),
)
filegroup(name = "android_api26_stubs", srcs = glob(["prebuilt/sysroot/usr/lib/aarch64-linux-android/26/*.so"]))
filegroup(name = "android_api26_libc_stub", srcs = ["prebuilt/sysroot/usr/lib/aarch64-linux-android/26/libc.so"])
filegroup(
    name = "llvm_tool_files",
    srcs = glob(["prebuilt/**"], exclude = _UNUSED_LLVM_TOOL_EXCLUDES),
)
filegroup(
    name = "sysroot_files",
    srcs = glob(["prebuilt/sysroot/**"], exclude = _UNUSED_SYSROOT_EXCLUDES),
)
filegroup(
    name = "all_llvm_files",
    srcs = [":llvm_tool_files", ":sysroot_files"],
)
filegroup(name = "empty", srcs = [])

cc_import(
    name = "libclang",
    shared_library = "{libclang_rel}",
)

ndk_tools_toolchain(
    name = "ndk_tools_info",
    all_llvm_files = ":all_llvm_files",
    android_api26_libc_stub = ":android_api26_libc_stub",
    android_api26_stubs = ":android_api26_stubs",
    clang = ":clang",
    clang_format = ":clang_format",
    clangxx = ":clangxx",
    libclang_files = ":libclang_files",
    libclang_runtime_files = ":libclang_runtime_files",
    lld = ":lld",
    llvm_ar = ":llvm_ar",
    llvm_nm = ":llvm_nm",
    llvm_objcopy = ":llvm_objcopy",
    llvm_objdump = ":llvm_objdump",
    llvm_readelf = ":llvm_readelf",
    llvm_runtime_libs = ":llvm_runtime_libs",
    llvm_strip = ":llvm_strip",
    llvm_tool_files = ":llvm_tool_files",
    sysroot_files = ":sysroot_files",
)

# 1. Android ARM64 API 26 toolchain (prioritizes API 26 dynamic libc.so over static libc.a)
ndk_llvm_cc_toolchain_config(
    name = "android_arm64_api26_config",
    is_windows = {is_windows_bzl},
    mode = "android_arm64_api26",
    ndk_prebuilt_abs = "{prebuilt_abs}",
)

cc_toolchain(
    name = "cc_toolchain_android_arm64_api26",
    all_files = ":all_llvm_files",
    ar_files = ":all_llvm_files",
    as_files = ":all_llvm_files",
    compiler_files = ":all_llvm_files",
    dwp_files = ":empty",
    linker_files = ":all_llvm_files",
    objcopy_files = ":all_llvm_files",
    strip_files = ":all_llvm_files",
    toolchain_config = ":android_arm64_api26_config",
    toolchain_identifier = "ndk-llvm-android_arm64_api26",
)

# 2. Linux ARM64 Guest glibc 2.37 + libc++ 18 headers (no implicit -lc++)
filegroup(
    name = "linux_arm64_guest_files",
    srcs = [":llvm_tool_files", "{winsys_sysroot}"],
)

ndk_llvm_cc_toolchain_config(
    name = "linux_arm64_guest_config",
    is_windows = {is_windows_bzl},
    mode = "linux_arm64_guest",
    ndk_prebuilt_abs = "{prebuilt_abs}",
    sysroot = "{winsys_sysroot}",
)

cc_toolchain(
    name = "cc_toolchain_linux_arm64_guest",
    all_files = ":linux_arm64_guest_files",
    ar_files = ":linux_arm64_guest_files",
    as_files = ":linux_arm64_guest_files",
    compiler_files = ":linux_arm64_guest_files",
    dwp_files = ":empty",
    linker_files = ":linux_arm64_guest_files",
    objcopy_files = ":linux_arm64_guest_files",
    strip_files = ":linux_arm64_guest_files",
    toolchain_config = ":linux_arm64_guest_config",
    toolchain_identifier = "ndk-llvm-linux_arm64_guest",
)

# 3. Linux ARM64 static musl
filegroup(
    name = "linux_arm64_musl_files",
    srcs = [":llvm_tool_files", "{musl_sysroot}"],
)

ndk_llvm_cc_toolchain_config(
    name = "linux_arm64_musl_config",
    is_windows = {is_windows_bzl},
    mode = "linux_arm64_musl",
    ndk_prebuilt_abs = "{prebuilt_abs}",
    sysroot = "{musl_sysroot}",
)

cc_toolchain(
    name = "cc_toolchain_linux_arm64_musl",
    all_files = ":linux_arm64_musl_files",
    ar_files = ":linux_arm64_musl_files",
    as_files = ":linux_arm64_musl_files",
    compiler_files = ":linux_arm64_musl_files",
    dwp_files = ":empty",
    linker_files = ":linux_arm64_musl_files",
    objcopy_files = ":linux_arm64_musl_files",
    strip_files = ":linux_arm64_musl_files",
    toolchain_config = ":linux_arm64_musl_config",
    toolchain_identifier = "ndk-llvm-linux_arm64_musl",
)

# 4. Linux x86_64 glibc 2.44
filegroup(
    name = "x86_64_linux_gnu_files",
    srcs = [":llvm_tool_files", "{x86_64_sysroot}"],
)

ndk_llvm_cc_toolchain_config(
    name = "x86_64_linux_gnu_config",
    is_windows = {is_windows_bzl},
    mode = "x86_64_linux_gnu",
    ndk_prebuilt_abs = "{prebuilt_abs}",
    sysroot = "{x86_64_sysroot}",
)

cc_toolchain(
    name = "cc_toolchain_x86_64_linux_gnu",
    all_files = ":x86_64_linux_gnu_files",
    ar_files = ":x86_64_linux_gnu_files",
    as_files = ":x86_64_linux_gnu_files",
    compiler_files = ":x86_64_linux_gnu_files",
    dwp_files = ":empty",
    linker_files = ":x86_64_linux_gnu_files",
    objcopy_files = ":x86_64_linux_gnu_files",
    strip_files = ":x86_64_linux_gnu_files",
    toolchain_config = ":x86_64_linux_gnu_config",
    toolchain_identifier = "ndk-llvm-x86_64_linux_gnu",
)
""".format(
        exe = exe,
        libclang_rel = libclang_rel,
        is_windows_bzl = is_windows_bzl,
        prebuilt_abs = prebuilt_abs,
        config_bzl = config_bzl,
        tools_bzl = tools_bzl,
        winsys_sysroot = winsys_sysroot,
        musl_sysroot = musl_sysroot,
        x86_64_sysroot = x86_64_sysroot,
    )

def _ndk_tools_repo_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    gradle_props_txt = _read_optional_file(rctx, ws_root, ["android/gradle.properties"])
    if not gradle_props_txt:
        fail("Unable to find android/gradle.properties")
    props = _parse_properties(gradle_props_txt)
    ndk_version = props.get("ndkVersion")
    cmake_version = props.get("cmakeVersion")
    if not ndk_version:
        fail("ndkVersion missing from gradle.properties")
    if not cmake_version:
        fail("cmakeVersion missing from gradle.properties")

    sdk_dir = _resolve_sdk_dir(rctx, ws_root)
    ndk_root = rctx.path(_resolve_ndk_dir(rctx, sdk_dir, ndk_version)).realpath
    prebuilt_parent = ndk_root.get_child("toolchains/llvm/prebuilt")
    prebuilt = None
    for e in prebuilt_parent.readdir():
        if e.is_dir:
            prebuilt = e.realpath
            break
    if not prebuilt:
        fail("Android NDK missing toolchains/llvm/prebuilt directory under {}".format(ndk_root))

    sdk_cmake_bin = rctx.path(_resolve_sdk_cmake_bin(rctx, sdk_dir, str(ndk_root), cmake_version)).realpath

    rctx.symlink(prebuilt, "prebuilt")
    rctx.symlink(ndk_root, "ndk")
    rctx.symlink(sdk_cmake_bin, "sdk_cmake_bin")

    is_windows = rctx.os.name.startswith("windows")
    exe = ".exe" if is_windows else ""
    is_mac = rctx.os.name.startswith("mac")

    if is_windows:
        host_os_compat = '"@platforms//os:windows"'
    elif is_mac:
        host_os_compat = '"@platforms//os:macos"'
    else:
        arch_lower = rctx.os.arch.lower()
        cpu_constraint = "@platforms//cpu:aarch64" if arch_lower in ("aarch64", "arm64") else "@platforms//cpu:x86_64"
        host_os_compat = '"@platforms//os:linux", "{}"'.format(cpu_constraint)

    if is_windows:
        libclang_rel = "prebuilt/bin/libclang.dll"
    elif is_mac:
        libclang_rel = "prebuilt/lib/libclang.dylib"
    else:
        libclang_rel = _find_linux_libclang(prebuilt)

    py_rel = "prebuilt/python3/python.exe" if is_windows else "prebuilt/python3/bin/python3"
    py_abs = prebuilt.get_child("python3/python.exe" if is_windows else "python3/bin/python3")
    if not py_abs.exists:
        fail("Android NDK missing bundled Python interpreter: {}".format(py_abs))
    py_probe = rctx.execute([
        str(py_abs),
        "-c",
        "import sys; print(sys.version_info.major, sys.version_info.minor, sys.version_info.micro)",
    ])
    if py_probe.return_code != 0:
        fail("Failed probing NDK Python {}: {}".format(py_abs, py_probe.stderr))
    py_parts = py_probe.stdout.strip().split(" ")
    py_major, py_minor, py_micro = py_parts[0], py_parts[1], py_parts[2]

    common_body = _render_common_ndk_build(
        exe = exe,
        libclang_rel = libclang_rel,
        is_windows_bzl = "True" if is_windows else "False",
        prebuilt_abs = str(prebuilt).replace("\\", "/"),
        config_bzl = str(rctx.attr._config_bzl),
        tools_bzl = str(rctx.attr._tools_bzl),
        winsys_sysroot = str(rctx.attr._winsys_sysroot),
        musl_sysroot = str(rctx.attr._musl_sysroot),
        x86_64_sysroot = str(rctx.attr._x86_64_sysroot),
    )

    local_extra = """load("@rules_python//python:py_exec_tools_toolchain.bzl", "py_exec_tools_toolchain")
load("@rules_python//python:py_runtime.bzl", "py_runtime")
load("@rules_python//python:py_runtime_pair.bzl", "py_runtime_pair")

filegroup(name = "python3", srcs = ["{py_rel}"])
filegroup(name = "sdk_cmake", srcs = ["sdk_cmake_bin/cmake{exe}"])
filegroup(name = "sdk_ctest", srcs = ["sdk_cmake_bin/ctest{exe}"])
filegroup(name = "sdk_ninja", srcs = ["sdk_cmake_bin/ninja{exe}"])

py_runtime(
    name = "ndk_py3_runtime",
    implementation_name = "cpython",
    interpreter_path = "{py_abs}",
    interpreter_version_info = {{
        "major": "{py_major}",
        "minor": "{py_minor}",
        "micro": "{py_micro}",
    }},
    pyc_tag = "cpython-{py_major}{py_minor}",
    python_version = "PY3",
)

py_runtime_pair(
    name = "ndk_python_runtimes",
    py2_runtime = None,
    py3_runtime = ":ndk_py3_runtime",
)

py_exec_tools_toolchain(
    name = "ndk_py_exec_tools_impl",
    precompiler = "@rules_python//tools/precompiler:precompiler",
)

toolchain(
    name = "toolchain_python",
    exec_compatible_with = ["{local_constraint}"],
    toolchain = ":ndk_python_runtimes",
    toolchain_type = "@rules_python//python:toolchain_type",
)

toolchain(
    name = "toolchain_python_builtin",
    exec_compatible_with = ["{local_constraint}"],
    toolchain = ":ndk_python_runtimes",
    toolchain_type = "@bazel_tools//tools/python:toolchain_type",
)

toolchain(
    name = "toolchain_python_exec_tools",
    toolchain = ":ndk_py_exec_tools_impl",
    toolchain_type = "@rules_python//python:exec_tools_toolchain_type",
)

toolchain(
    name = "toolchain_ndk_tools",
    exec_compatible_with = [{host_os_compat}, "{local_constraint}"],
    toolchain = ":ndk_tools_info",
    toolchain_type = "{tools_toolchain_type}",
)

toolchain(
    name = "toolchain_android_arm64_api26",
    exec_compatible_with = [{host_os_compat}, "{local_constraint}"],
    target_compatible_with = [
        "@platforms//os:android",
        "@platforms//cpu:aarch64",
        "{bionic_constraint}",
    ],
    toolchain = ":cc_toolchain_android_arm64_api26",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)

toolchain(
    name = "toolchain_linux_arm64_guest",
    exec_compatible_with = [{host_os_compat}, "{local_constraint}"],
    target_compatible_with = [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
        "{gnu_constraint}",
    ],
    toolchain = ":cc_toolchain_linux_arm64_guest",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)

toolchain(
    name = "toolchain_linux_arm64_musl",
    exec_compatible_with = [{host_os_compat}, "{local_constraint}"],
    target_compatible_with = [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
        "{musl_constraint}",
    ],
    toolchain = ":cc_toolchain_linux_arm64_musl",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)

toolchain(
    name = "toolchain_x86_64_linux_gnu",
    exec_compatible_with = [{host_os_compat}, "{local_constraint}"],
    target_compatible_with = [
        "@platforms//os:linux",
        "@platforms//cpu:x86_64",
        "{gnu_constraint}",
    ],
    toolchain = ":cc_toolchain_x86_64_linux_gnu",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)
""".format(
        exe = exe,
        py_rel = py_rel,
        py_abs = str(py_abs).replace("\\", "/"),
        py_major = py_major,
        py_minor = py_minor,
        py_micro = py_micro,
        host_os_compat = host_os_compat,
        local_constraint = str(rctx.attr._local_constraint),
        tools_toolchain_type = str(rctx.attr._tools_toolchain_type),
        bionic_constraint = str(rctx.attr._bionic_constraint),
        gnu_constraint = str(rctx.attr._gnu_constraint),
        musl_constraint = str(rctx.attr._musl_constraint),
    )

    # Place load() statements at top of BUILD.bazel (Starlark requires loads first).
    extra_lines = local_extra.splitlines()
    extra_loads = [l for l in extra_lines if l.startswith("load(")]
    extra_rest = [l for l in extra_lines if not l.startswith("load(")]
    rctx.file(
        "BUILD.bazel",
        content = "\n".join(extra_loads) + "\n" + common_body + "\n" + "\n".join(extra_rest) + "\n",
        executable = False,
    )

def _find_host_python_for_extract(rctx, ws_root, ndk_version):
    py = rctx.which("python3") or rctx.which("python")
    if py:
        return str(py)
    sdk_dir = _resolve_sdk_dir(rctx, ws_root)
    local_ndk = _try_resolve_ndk_dir(rctx, sdk_dir, ndk_version)
    if local_ndk:
        prebuilt_parent = rctx.path(local_ndk).realpath.get_child("toolchains/llvm/prebuilt")
        if prebuilt_parent.exists:
            is_win = rctx.os.name.startswith("windows")
            rel = "python3/python.exe" if is_win else "python3/bin/python3"
            for e in prebuilt_parent.readdir():
                if e.is_dir:
                    cand = e.get_child(rel)
                    if cand.exists:
                        return str(cand)
    fail("python3 is required to extract the Linux x86_64 Android NDK archive for RBE")

def _ndk_linux_x86_64_repo_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    is_linux_x64 = ("linux" in rctx.os.name.lower()) and (rctx.os.arch.lower() in ("amd64", "x86_64"))
    prebuilt = None

    # Reuse locally installed Linux x86_64 NDK (e.g. Linux CI / workstation) with zero extra download.
    if is_linux_x64:
        sdk_dir = _resolve_sdk_dir(rctx, ws_root)
        local_ndk = _try_resolve_ndk_dir(rctx, sdk_dir, rctx.attr.ndk_version)
        if local_ndk:
            cand = rctx.path(local_ndk).realpath.get_child("toolchains/llvm/prebuilt/linux-x86_64")
            if cand.exists:
                rctx.symlink(cand.realpath, "prebuilt")
                prebuilt = rctx.path("prebuilt")

    if not prebuilt:
        rctx.report_progress("Downloading Linux x86_64 Android NDK {} for RBE".format(rctx.attr.ndk_version))
        rctx.download(
            url = rctx.attr.url,
            output = "_ndk_linux.zip",
        )
        python = _find_host_python_for_extract(rctx, ws_root, rctx.attr.ndk_version)
        script = rctx.path(rctx.attr._extract_script)
        rctx.watch(script)
        rctx.report_progress("Extracting slim Linux x86_64 NDK LLVM toolchain")
        res = rctx.execute(
            [python, str(script), str(rctx.path("_ndk_linux.zip")), rctx.attr.sha1, str(rctx.path("prebuilt"))],
            timeout = 600,
        )
        if res.return_code != 0:
            fail("Failed extracting Linux x86_64 NDK:\n{}\n{}".format(res.stdout, res.stderr))
        rctx.delete("_ndk_linux.zip")
        prebuilt = rctx.path("prebuilt")

    libclang_rel = _find_linux_libclang(prebuilt)
    rctx.file(
        "BUILD.bazel",
        content = _render_common_ndk_build(
            exe = "",
            libclang_rel = libclang_rel,
            is_windows_bzl = "False",
            prebuilt_abs = "",
            config_bzl = str(rctx.attr._config_bzl),
            tools_bzl = str(rctx.attr._tools_bzl),
            winsys_sysroot = str(rctx.attr._winsys_sysroot),
            musl_sysroot = str(rctx.attr._musl_sysroot),
            x86_64_sysroot = str(rctx.attr._x86_64_sysroot),
        ),
        executable = False,
    )

_COMMON_ATTRS = {
    "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    "_config_bzl": attr.label(default = Label("//bazel/toolchains/ndk:ndk_llvm_cc_toolchain_config.bzl")),
    "_tools_bzl": attr.label(default = Label("//bazel/toolchains/ndk:tools_toolchain.bzl")),
    "_winsys_sysroot": attr.label(default = Label("@winsys_guest_sysroot//:sysroot")),
    "_musl_sysroot": attr.label(default = Label("@musl_arm64_sysroot//:sysroot")),
    "_x86_64_sysroot": attr.label(default = Label("@x86_64_guest_sysroot//:sysroot")),
}

_ndk_tools_repo = repository_rule(
    implementation = _ndk_tools_repo_impl,
    attrs = dict(
        _COMMON_ATTRS,
        _bionic_constraint = attr.label(default = Label("//bazel/platforms:bionic")),
        _gnu_constraint = attr.label(default = Label("//bazel/platforms:gnu")),
        _musl_constraint = attr.label(default = Label("//bazel/platforms:musl")),
        _local_constraint = attr.label(default = Label("//bazel/platforms:local")),
        _tools_toolchain_type = attr.label(default = Label("//bazel/toolchains/ndk:tools_toolchain_type")),
    ),
    environ = [
        "ANDROID_NDK_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
    ],
    local = True,
)

_ndk_linux_x86_64_repo = repository_rule(
    implementation = _ndk_linux_x86_64_repo_impl,
    attrs = dict(
        _COMMON_ATTRS,
        ndk_version = attr.string(mandatory = True),
        url = attr.string(mandatory = True),
        sha1 = attr.string(mandatory = True),
        _extract_script = attr.label(default = Label("//bazel/toolchains/ndk:extract_linux_ndk.py")),
    ),
    environ = [
        "ANDROID_NDK_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
    ],
)

def _extract_xml_tag(block, tag_prefix, end_tag):
    start = block.find(tag_prefix)
    if start < 0:
        return ""
    gt = block.find(">", start)
    if gt < 0:
        return ""
    end = block.find(end_tag, gt + 1)
    if end < 0:
        return ""
    return block[gt + 1:end].strip()

def _resolve_linux_ndk_from_sdk_xml(mctx, ndk_version):
    mctx.download(url = _ANDROID_SDK_REPO_XML, output = "_android_sdk_repo.xml")
    xml_txt = mctx.read("_android_sdk_repo.xml")
    needle = 'path="ndk;{}"'.format(ndk_version)
    pkg_start = xml_txt.find(needle)
    if pkg_start < 0:
        fail("Android SDK repository2-3.xml missing package ndk;{}".format(ndk_version))
    pkg_end = xml_txt.find("</remotePackage>", pkg_start)
    if pkg_end < 0:
        fail("Malformed remotePackage for ndk;{} in repository2-3.xml".format(ndk_version))
    pkg_block = xml_txt[pkg_start:pkg_end]
    for chunk in pkg_block.split("<archive>")[1:]:
        arch = chunk.split("</archive>")[0]
        if _extract_xml_tag(arch, "<host-os", "</host-os>") != "linux":
            continue
        rel_url = _extract_xml_tag(arch, "<url", "</url>")
        sha1 = _extract_xml_tag(arch, "<checksum", "</checksum>")
        if not rel_url or not sha1:
            fail("Malformed linux archive for ndk;{} in repository2-3.xml".format(ndk_version))
        full_url = rel_url if rel_url.startswith("http") else (_ANDROID_SDK_REPO_BASE + rel_url)
        return {"url": full_url, "sha1": sha1.lower()}
    fail("Android SDK repository2-3.xml missing linux archive for ndk;{}".format(ndk_version))

def _ndk_tools_impl(mctx):
    ws_root = mctx.path(Label("//:MODULE.bazel")).dirname
    props_txt = mctx.read(ws_root.get_child("android/gradle.properties"))
    ndk_version = _parse_properties(props_txt).get("ndkVersion")
    if not ndk_version:
        fail("ndkVersion missing from android/gradle.properties")

    linux_meta = mctx.facts.get(ndk_version)
    if not linux_meta:
        linux_meta = _resolve_linux_ndk_from_sdk_xml(mctx, ndk_version)

    _ndk_tools_repo(name = "ndk_tools")
    _ndk_linux_x86_64_repo(
        name = "ndk_tools_linux_x86_64",
        ndk_version = ndk_version,
        url = linux_meta["url"],
        sha1 = linux_meta["sha1"],
    )
    return mctx.extension_metadata(
        reproducible = True,
        facts = {ndk_version: linux_meta},
    )

ndk_tools = module_extension(
    implementation = _ndk_tools_impl,
)
