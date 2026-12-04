"""Single-source Android NDK + SDK Bzlmod extension (`@rosetta_ndk_tools`).

Resolves exact-version Android NDK (`ndkVersion`) and SDK CMake (`cmakeVersion`) pinned in
`gradle.properties` from `ANDROID_NDK_HOME`, `ANDROID_HOME`/`ANDROID_SDK_ROOT`, or
`local.properties` (`sdk.dir`), and exposes a single unified repository with:
- Unified NDK-LLVM C/C++ toolchains for Android ARM64 API 26 and all Linux guest targets
  (zero standalone LLVM download, zero `rules_android_ndk`, zero Zig)
- NDK LLVM tools + `libclang` for `bindgen` and `tools/device`
- NDK's bundled Python 3.11+ registered as the workspace Python toolchain (zero standalone Python download)
- Android SDK `cmake`, `ctest`, and `ninja` (zero `rules_foreign_cc` CMake/Ninja duplication)
"""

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

def _resolve_ndk_dir(rctx, sdk_dir, ndk_version):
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

    fail(
        "Unable to locate Android NDK {ver}. Set ANDROID_NDK_HOME, ANDROID_HOME, or sdk.dir in local.properties."
            .format(ver = ndk_version),
    )

def _resolve_sdk_cmake_bin(rctx, sdk_dir, ndk_dir, cmake_version):
    candidates = []
    if sdk_dir:
        candidates.append(rctx.path(sdk_dir).get_child("cmake").get_child(cmake_version).get_child("bin"))
    # Fallback: infer SDK root from <sdk>/ndk/<version>
    inferred_sdk = rctx.path(ndk_dir).dirname.dirname
    candidates.append(inferred_sdk.get_child("cmake").get_child(cmake_version).get_child("bin"))

    for cand in candidates:
        if cand.exists:
            return str(cand)

    fail(
        "Unable to locate Android SDK CMake {ver} (provides ninja/cmake/ctest). Install sdk;cmake;{ver}."
            .format(ver = cmake_version),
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
        host_exec_compat = '["@platforms//os:windows"]'
    elif is_mac:
        host_exec_compat = '["@platforms//os:macos"]'
    else:
        arch_lower = rctx.os.arch.lower()
        cpu_constraint = "@platforms//cpu:aarch64" if arch_lower in ("aarch64", "arm64") else "@platforms//cpu:x86_64"
        host_exec_compat = '["@platforms//os:linux", "{}"]'.format(cpu_constraint)

    libclang_rel = None
    if is_windows:
        libclang_rel = "prebuilt/bin/libclang.dll"
    elif is_mac:
        libclang_rel = "prebuilt/lib/libclang.dylib"
    else:
        for subdir in ("lib", "lib64"):
            d = prebuilt.get_child(subdir)
            if not d.exists:
                continue
            exact = d.get_child("libclang.so")
            if exact.exists:
                libclang_rel = "prebuilt/{}/libclang.so".format(subdir)
                break
            for entry in d.readdir():
                n = entry.basename
                if n.startswith("libclang.so."):
                    libclang_rel = "prebuilt/{}/{}".format(subdir, n)
                    break
            if libclang_rel:
                break
        if not libclang_rel:
            fail("Android NDK missing libclang shared library under {}".format(prebuilt))

    # Locate NDK's bundled Python 3 interpreter (reused as the single workspace Python toolchain).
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

    rctx.file(
        "BUILD.bazel",
        content = """load("@rules_cc//cc:defs.bzl", "cc_import", "cc_toolchain")
load("@rules_python//python:py_exec_tools_toolchain.bzl", "py_exec_tools_toolchain")
load("@rules_python//python:py_runtime.bzl", "py_runtime")
load("@rules_python//python:py_runtime_pair.bzl", "py_runtime_pair")
load("{config_bzl}", "ndk_llvm_cc_toolchain_config")

package(default_visibility = ["//visibility:public"])

_LLVM_RUNTIME_LIB_EXCLUDES = [
    "prebuilt/lib/clang/**",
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
]

# NDK LLVM tools & libclang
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
filegroup(name = "python3", srcs = ["{py_rel}"])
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

# Android SDK CMake / CTest / Ninja (single source shared by Meson builds & tools/device box64)
filegroup(name = "sdk_cmake", srcs = ["sdk_cmake_bin/cmake{exe}"])
filegroup(name = "sdk_ctest", srcs = ["sdk_cmake_bin/ctest{exe}"])
filegroup(name = "sdk_ninja", srcs = ["sdk_cmake_bin/ninja{exe}"])

cc_import(
    name = "libclang",
    shared_library = "{libclang_rel}",
)

# 0. NDK bundled Python {py_major}.{py_minor}.{py_micro} toolchain (zero standalone Python download)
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

toolchain(
    name = "toolchain_android_arm64_api26",
    exec_compatible_with = {host_exec_compat},
    target_compatible_with = [
        "@platforms//os:android",
        "@platforms//cpu:aarch64",
        "{bionic_constraint}",
    ],
    toolchain = ":cc_toolchain_android_arm64_api26",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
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

toolchain(
    name = "toolchain_linux_arm64_guest",
    exec_compatible_with = {host_exec_compat},
    target_compatible_with = [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
        "{gnu_constraint}",
    ],
    toolchain = ":cc_toolchain_linux_arm64_guest",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)

# 3. Linux ARM64 static musl (replaces Zig)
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

toolchain(
    name = "toolchain_linux_arm64_musl",
    exec_compatible_with = {host_exec_compat},
    target_compatible_with = [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
        "{musl_constraint}",
    ],
    toolchain = ":cc_toolchain_linux_arm64_musl",
    toolchain_type = "@bazel_tools//tools/cpp:toolchain_type",
)

# 4. Linux x86_64 glibc 2.44 (upgraded x64 benchmarks & tests; replaces Zig)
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

toolchain(
    name = "toolchain_x86_64_linux_gnu",
    exec_compatible_with = {host_exec_compat},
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
            libclang_rel = libclang_rel,
            py_rel = py_rel,
            py_abs = str(py_abs).replace("\\", "/"),
            py_major = py_major,
            py_minor = py_minor,
            py_micro = py_micro,
            is_windows_bzl = "True" if is_windows else "False",
            host_exec_compat = host_exec_compat,
            prebuilt_abs = str(prebuilt).replace("\\", "/"),
            config_bzl = str(rctx.attr._config_bzl),
            winsys_sysroot = str(rctx.attr._winsys_sysroot),
            musl_sysroot = str(rctx.attr._musl_sysroot),
            x86_64_sysroot = str(rctx.attr._x86_64_sysroot),
            bionic_constraint = str(rctx.attr._bionic_constraint),
            gnu_constraint = str(rctx.attr._gnu_constraint),
            musl_constraint = str(rctx.attr._musl_constraint),
            local_constraint = str(rctx.attr._local_constraint),
        ),
        executable = False,
    )

_ndk_tools_repo = repository_rule(
    implementation = _ndk_tools_repo_impl,
    attrs = {
        "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
        "_config_bzl": attr.label(default = Label("//bazel/toolchains/ndk:ndk_llvm_cc_toolchain_config.bzl")),
        "_winsys_sysroot": attr.label(default = Label("@winsys_guest_sysroot//:sysroot")),
        "_musl_sysroot": attr.label(default = Label("@musl_arm64_sysroot//:sysroot")),
        "_x86_64_sysroot": attr.label(default = Label("@x86_64_guest_sysroot//:sysroot")),
        "_bionic_constraint": attr.label(default = Label("//bazel/platforms:bionic")),
        "_gnu_constraint": attr.label(default = Label("//bazel/platforms:gnu")),
        "_musl_constraint": attr.label(default = Label("//bazel/platforms:musl")),
        "_local_constraint": attr.label(default = Label("//bazel/platforms:local")),
    },
    environ = [
        "ANDROID_NDK_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
    ],
    local = True,
)

def _rosetta_ndk_impl(mctx):
    _ndk_tools_repo(name = "rosetta_ndk_tools")
    return mctx.extension_metadata(reproducible = True)

rosetta_ndk = module_extension(
    implementation = _rosetta_ndk_impl,
)
