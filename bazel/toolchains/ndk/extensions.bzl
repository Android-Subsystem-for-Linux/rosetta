"""Single-source Android NDK Bzlmod extension (`@ndk_tools` + lazy `@ndk_tools_linux_x86_64`).

Resolves exact-version Android NDK (`ANDROID_NDK_VERSION`) pinned in
`bazel/toolchains/android_versions.bzl`:
- `@ndk_tools` (`local = True`): local host NDK for default `:local` builds on macOS, Linux,
  and Windows (zero extra download, zero standalone LLVM download).
- `@ndk_tools_linux_x86_64` (lazy): Linux x86_64 NDK LLVM/sysroot used strictly when `:rbe`
  execution is selected (`--config=rbe`). On Linux x86_64 hosts with matching local NDK it symlinks
  locally with zero download; on macOS/Windows/Linux-arm64 hosts it downloads the official archive
  resolved from Google's `repository2-3.xml`, verifies SHA-1, and extracts only the slim subset.
"""

load(
    "//bazel/toolchains:android_repo_common.bzl",
    "ANDROID_SDK_REPO_XML",
    "find_host_python_for_extract",
    "resolve_sdk_dir",
    "resolve_sdk_xml_archive",
    "try_resolve_ndk_dir",
)
load(
    "//bazel/toolchains:android_versions.bzl",
    "ANDROID_MIN_SDK",
    "ANDROID_NDK_VERSION",
)

def _resolve_ndk_dir(rctx, sdk_dir, ndk_version):
    found = try_resolve_ndk_dir(rctx, sdk_dir, ndk_version)
    if found:
        return found
    fail(
        "Unable to locate Android NDK {ver}. Set ANDROID_NDK_HOME, ANDROID_HOME, or sdk.dir in local.properties."
            .format(ver = ndk_version),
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

def _unused_android_api_excludes(prebuilt, min_sdk):
    min_sdk_str = str(min_sdk)
    arm64_lib_dir = prebuilt.get_child("sysroot/usr/lib/aarch64-linux-android")
    if not arm64_lib_dir.exists:
        return []
    return [
        "prebuilt/sysroot/usr/lib/aarch64-linux-android/" + entry.basename + "/**"
        for entry in sorted(arm64_lib_dir.readdir(), key = lambda p: p.basename)
        if entry.is_dir and entry.basename.isdigit() and entry.basename != min_sdk_str
    ]

def _build_ndk_glob_excludes(slim_excludes, prebuilt, min_sdk):
    cross_triple_excludes = [
        "prebuilt/lib/" + triple + "/**"
        for triple in slim_excludes["cross_triples"]
    ]
    common_lib_excludes = (
        [d + "/**" for d in slim_excludes["lib_dirs"]] +
        [g + "/**" for g in slim_excludes["lib_dir_globs"]] +
        slim_excludes["lib_globs"] +
        slim_excludes["glob_only_lib_globs"]
    )
    clang_rt_excludes = (
        ["clang/*/lib/linux/" + arch + "/**" for arch in slim_excludes["clang_rt_arch_dirs"]] +
        ["clang/*/lib/linux/" + pat for pat in slim_excludes["clang_rt_arch_globs"]] +
        ["clang/*/lib/linux/**/" + pat for pat in slim_excludes["clang_rt_basename_globs"]]
    )
    llvm_runtime_lib_excludes = cross_triple_excludes + [
        "prebuilt/" + lib_dir + "/" + pat
        for lib_dir in ("lib", "lib64")
        for pat in ["clang/**", "**/*.a"] + common_lib_excludes
    ]
    unused_sysroot_excludes = [
        "prebuilt/sysroot/usr/lib/" + arch_dir + "/**"
        for arch_dir in slim_excludes["sysroot_arch_dirs"]
    ] + _unused_android_api_excludes(prebuilt, min_sdk)
    unused_llvm_tool_excludes = (
        ["prebuilt/" + d + "/**" for d in slim_excludes["top_level_dirs"]] +
        ["prebuilt/sysroot/**"] +
        ["prebuilt/bin/" + pat for pat in slim_excludes["bin_globs"]] +
        cross_triple_excludes +
        [
            "prebuilt/" + lib_dir + "/" + pat
            for lib_dir in ("lib", "lib64")
            for pat in common_lib_excludes + clang_rt_excludes
        ]
    )
    return struct(
        llvm_runtime_lib_excludes = llvm_runtime_lib_excludes,
        unused_sysroot_excludes = unused_sysroot_excludes,
        unused_llvm_tool_excludes = unused_llvm_tool_excludes,
    )

def _render_sysroot_cc_toolchain(mode, sysroot, is_windows_bzl, prebuilt_abs):
    return """filegroup(
    name = "{mode}_files",
    srcs = [":llvm_tool_files", "{sysroot}"],
)

ndk_llvm_cc_toolchain_config(
    name = "{mode}_config",
    is_windows = {is_windows_bzl},
    mode = "{mode}",
    ndk_prebuilt_abs = "{prebuilt_abs}",
    sysroot = "{sysroot}",
)

cc_toolchain(
    name = "cc_toolchain_{mode}",
    all_files = ":{mode}_files",
    ar_files = ":ar_tool_files",
    as_files = ":{mode}_files",
    compiler_files = ":{mode}_files",
    dwp_files = ":empty",
    linker_files = ":{mode}_files",
    objcopy_files = ":objcopy_tool_files",
    strip_files = ":strip_tool_files",
    toolchain_config = ":{mode}_config",
    toolchain_identifier = "ndk-llvm-{mode}",
)""".format(
        mode = mode,
        sysroot = sysroot,
        is_windows_bzl = is_windows_bzl,
        prebuilt_abs = prebuilt_abs,
    )

def _render_pe_cc_toolchain(mode, is_windows_bzl, prebuilt_abs):
    return """ndk_llvm_cc_toolchain_config(
    name = "{mode}_config",
    is_windows = {is_windows_bzl},
    mode = "{mode}",
    ndk_prebuilt_abs = "{prebuilt_abs}",
)

cc_toolchain(
    name = "cc_toolchain_{mode}",
    all_files = ":llvm_tool_files",
    ar_files = ":ar_tool_files",
    as_files = ":llvm_tool_files",
    compiler_files = ":llvm_tool_files",
    dwp_files = ":empty",
    linker_files = ":llvm_tool_files",
    objcopy_files = ":objcopy_tool_files",
    strip_files = ":strip_tool_files",
    toolchain_config = ":{mode}_config",
    toolchain_identifier = "ndk-llvm-{mode}",
)""".format(
        mode = mode,
        is_windows_bzl = is_windows_bzl,
        prebuilt_abs = prebuilt_abs,
    )

def _render_common_ndk_build(
        exe,
        libclang_rel,
        is_windows_bzl,
        prebuilt,
        prebuilt_abs,
        config_bzl,
        tools_bzl,
        slim_excludes,
        min_sdk,
        linux_arm64_gnu_sysroot,
        linux_arm64_musl_sysroot,
        linux_x86_64_gnu_sysroot):
    excludes = _build_ndk_glob_excludes(slim_excludes, prebuilt, min_sdk)
    linux_toolchains = "\n\n".join([
        _render_sysroot_cc_toolchain(mode, sysroot, is_windows_bzl, prebuilt_abs)
        for mode, sysroot in (
            ("linux_arm64_gnu", linux_arm64_gnu_sysroot),
            ("linux_arm64_musl", linux_arm64_musl_sysroot),
            ("linux_x86_64_gnu", linux_x86_64_gnu_sysroot),
        )
    ] + [
        _render_pe_cc_toolchain(mode, is_windows_bzl, prebuilt_abs)
        for mode in (
            "windows_arm64_pe",
            "windows_arm64ec_pe",
        )
    ])
    return """load("@rules_cc//cc:defs.bzl", "cc_import", "cc_toolchain")
load("{config_bzl}", "ndk_llvm_cc_toolchain_config")
load("{tools_bzl}", "ndk_tools_toolchain")

package(default_visibility = ["//visibility:public"])

_LLVM_RUNTIME_LIB_EXCLUDES = {llvm_runtime_lib_excludes}

_UNUSED_SYSROOT_EXCLUDES = {unused_sysroot_excludes}

_UNUSED_LLVM_TOOL_EXCLUDES = {unused_llvm_tool_excludes}

filegroup(name = "clang", srcs = ["prebuilt/bin/clang{exe}"])
filegroup(name = "clangxx", srcs = ["prebuilt/bin/clang++{exe}"])
filegroup(name = "llvm_ar", srcs = ["prebuilt/bin/llvm-ar{exe}"])
filegroup(name = "llvm_dlltool", srcs = ["prebuilt/bin/llvm-dlltool{exe}"])
filegroup(name = "llvm_objcopy", srcs = ["prebuilt/bin/llvm-objcopy{exe}"])
filegroup(name = "llvm_objdump", srcs = ["prebuilt/bin/llvm-objdump{exe}"])
filegroup(name = "llvm_readelf", srcs = ["prebuilt/bin/llvm-readelf{exe}"])
filegroup(name = "llvm_readobj", srcs = ["prebuilt/bin/llvm-readobj{exe}"])
filegroup(name = "llvm_nm", srcs = ["prebuilt/bin/llvm-nm{exe}"])
filegroup(name = "llvm_strip", srcs = ["prebuilt/bin/llvm-strip{exe}"])
filegroup(name = "clang_format", srcs = ["prebuilt/bin/clang-format{exe}"])
filegroup(name = "lld", srcs = ["prebuilt/bin/ld.lld{exe}"])
filegroup(name = "lld_link", srcs = ["prebuilt/bin/lld-link{exe}"])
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
    name = "ar_tool_files",
    srcs = [
        ":llvm_ar",
        ":llvm_runtime_libs",
    ],
)
filegroup(
    name = "objcopy_tool_files",
    srcs = [
        ":llvm_objcopy",
        ":llvm_runtime_libs",
    ],
)
filegroup(
    name = "strip_tool_files",
    srcs = [
        ":llvm_objcopy",
        ":llvm_runtime_libs",
        ":llvm_strip",
    ],
)
filegroup(
    name = "clang_builtin_headers",
    srcs = glob(
        ["prebuilt/lib/clang/*/include/**", "prebuilt/lib64/clang/*/include/**"],
        allow_empty = True,
    ),
)
filegroup(
    name = "libclang_runtime_files",
    srcs = [
        ":clang_builtin_headers",
        ":libclang_files",
        ":llvm_runtime_libs",
    ],
)
filegroup(name = "android_min_sdk_stubs", srcs = glob(["prebuilt/sysroot/usr/lib/aarch64-linux-android/{min_sdk}/*.so"]))
filegroup(name = "android_min_sdk_libc_stub", srcs = ["prebuilt/sysroot/usr/lib/aarch64-linux-android/{min_sdk}/libc.so"])
filegroup(name = "android_arm64_libcxx_shared", srcs = ["prebuilt/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so"])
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
    android_min_sdk_libc_stub = ":android_min_sdk_libc_stub",
    android_min_sdk_stubs = ":android_min_sdk_stubs",
    android_arm64_libcxx_shared = ":android_arm64_libcxx_shared",
    clang = ":clang",
    clang_format = ":clang_format",
    clangxx = ":clangxx",
    clang_builtin_headers = ":clang_builtin_headers",
    libclang_files = ":libclang_files",
    libclang_runtime_files = ":libclang_runtime_files",
    lld = ":lld",
    lld_link = ":lld_link",
    llvm_ar = ":llvm_ar",
    llvm_dlltool = ":llvm_dlltool",
    llvm_nm = ":llvm_nm",
    llvm_objcopy = ":llvm_objcopy",
    llvm_objdump = ":llvm_objdump",
    llvm_readelf = ":llvm_readelf",
    llvm_readobj = ":llvm_readobj",
    llvm_runtime_libs = ":llvm_runtime_libs",
    llvm_strip = ":llvm_strip",
    llvm_tool_files = ":llvm_tool_files",
    sysroot_files = ":sysroot_files",
)

# Android ARM64 toolchain (prioritizes min-SDK dynamic libc.so over static libc.a)
ndk_llvm_cc_toolchain_config(
    name = "android_arm64_api29_config",
    is_windows = {is_windows_bzl},
    mode = "android_arm64_api29",
    ndk_prebuilt_abs = "{prebuilt_abs}",
)

cc_toolchain(
    name = "cc_toolchain_android_arm64_api29",
    all_files = ":all_llvm_files",
    ar_files = ":ar_tool_files",
    as_files = ":all_llvm_files",
    compiler_files = ":all_llvm_files",
    dwp_files = ":empty",
    linker_files = ":all_llvm_files",
    objcopy_files = ":objcopy_tool_files",
    strip_files = ":strip_tool_files",
    toolchain_config = ":android_arm64_api29_config",
    toolchain_identifier = "ndk-llvm-android_arm64_api29",
)

{linux_toolchains}
""".format(
        exe = exe,
        libclang_rel = libclang_rel,
        is_windows_bzl = is_windows_bzl,
        prebuilt_abs = prebuilt_abs,
        config_bzl = config_bzl,
        tools_bzl = tools_bzl,
        min_sdk = min_sdk,
        llvm_runtime_lib_excludes = json.encode_indent(excludes.llvm_runtime_lib_excludes, indent = "    "),
        unused_sysroot_excludes = json.encode_indent(excludes.unused_sysroot_excludes, indent = "    "),
        unused_llvm_tool_excludes = json.encode_indent(excludes.unused_llvm_tool_excludes, indent = "    "),
        linux_toolchains = linux_toolchains,
    )

def _ndk_tools_repo_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    ndk_version = ANDROID_NDK_VERSION

    sdk_dir = resolve_sdk_dir(rctx, ws_root)
    ndk_root = rctx.path(_resolve_ndk_dir(rctx, sdk_dir, ndk_version)).realpath
    prebuilt_parent = ndk_root.get_child("toolchains/llvm/prebuilt")
    prebuilt = None
    for e in prebuilt_parent.readdir():
        if e.is_dir:
            prebuilt = e.realpath
            break
    if not prebuilt:
        fail("Android NDK missing toolchains/llvm/prebuilt directory under {}".format(ndk_root))

    rctx.symlink(prebuilt, "prebuilt")
    rctx.symlink(ndk_root, "ndk")

    is_windows = rctx.os.name.startswith("windows")
    exe = ".exe" if is_windows else ""
    is_mac = rctx.os.name.startswith("mac")

    if is_windows:
        libclang_rel = "prebuilt/bin/libclang.dll"
    elif is_mac:
        libclang_rel = "prebuilt/lib/libclang.dylib"
    else:
        libclang_rel = _find_linux_libclang(prebuilt)

    slim_excludes = json.decode(rctx.read(rctx.attr._slim_excludes))
    common_body = _render_common_ndk_build(
        exe = exe,
        libclang_rel = libclang_rel,
        is_windows_bzl = "True" if is_windows else "False",
        prebuilt = prebuilt,
        prebuilt_abs = str(prebuilt).replace("\\", "/"),
        config_bzl = str(rctx.attr._config_bzl),
        tools_bzl = str(rctx.attr._tools_bzl),
        slim_excludes = slim_excludes,
        min_sdk = ANDROID_MIN_SDK,
        linux_arm64_gnu_sysroot = str(rctx.attr._linux_arm64_gnu_sysroot),
        linux_arm64_musl_sysroot = str(rctx.attr._linux_arm64_musl_sysroot),
        linux_x86_64_gnu_sysroot = str(rctx.attr._linux_x86_64_gnu_sysroot),
    )

    rctx.file(
        "BUILD.bazel",
        content = common_body,
        executable = False,
    )

def _ndk_linux_x86_64_repo_impl(rctx):
    ws_root = rctx.path(rctx.attr._root_marker).dirname
    is_linux_x64 = ("linux" in rctx.os.name.lower()) and (rctx.os.arch.lower() in ("amd64", "x86_64"))
    prebuilt = None

    # Reuse locally installed Linux x86_64 NDK (e.g. Linux CI / workstation) with zero extra download.
    if is_linux_x64:
        sdk_dir = resolve_sdk_dir(rctx, ws_root)
        local_ndk = try_resolve_ndk_dir(rctx, sdk_dir, rctx.attr.ndk_version)
        if local_ndk:
            cand = rctx.path(local_ndk).realpath.get_child("toolchains/llvm/prebuilt/linux-x86_64")
            if cand.exists:
                rctx.symlink(cand.realpath, "prebuilt")
                prebuilt = rctx.path("prebuilt")

    slim_excludes = json.decode(rctx.read(rctx.attr._slim_excludes))
    if not prebuilt:
        rctx.report_progress("Downloading Linux x86_64 Android NDK {} for RBE".format(rctx.attr.ndk_version))
        rctx.download(
            url = rctx.attr.url,
            output = "_ndk_linux.zip",
            integrity = rctx.attr.integrity,
        )
        python = find_host_python_for_extract(
            rctx,
            ws_root,
            rctx.attr.ndk_version,
            "the Linux x86_64 Android NDK archive for RBE",
        )
        script = rctx.path(rctx.attr._extract_script)
        excludes_file = rctx.path(rctx.attr._slim_excludes)
        archive_extract = rctx.path(rctx.attr._archive_extract)
        rctx.watch(script)
        rctx.watch(archive_extract)
        rctx.report_progress("Extracting slim Linux x86_64 NDK LLVM toolchain")
        res = rctx.execute(
            [
                python,
                str(script),
                str(rctx.path("_ndk_linux.zip")),
                rctx.attr.sha1,
                str(rctx.path("prebuilt")),
                str(excludes_file),
                str(ANDROID_MIN_SDK),
            ],
            environment = {"PYTHONPATH": str(ws_root)},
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
            prebuilt = prebuilt,
            prebuilt_abs = "",
            config_bzl = str(rctx.attr._config_bzl),
            tools_bzl = str(rctx.attr._tools_bzl),
            slim_excludes = slim_excludes,
            min_sdk = ANDROID_MIN_SDK,
            linux_arm64_gnu_sysroot = str(rctx.attr._linux_arm64_gnu_sysroot),
            linux_arm64_musl_sysroot = str(rctx.attr._linux_arm64_musl_sysroot),
            linux_x86_64_gnu_sysroot = str(rctx.attr._linux_x86_64_gnu_sysroot),
        ),
        executable = False,
    )

_COMMON_ATTRS = {
    "_root_marker": attr.label(default = Label("//:MODULE.bazel")),
    "_config_bzl": attr.label(default = Label("//bazel/toolchains/ndk:ndk_llvm_cc_toolchain_config.bzl")),
    "_tools_bzl": attr.label(default = Label("//bazel/toolchains/ndk:tools_toolchain.bzl")),
    "_slim_excludes": attr.label(default = Label("//bazel/toolchains/ndk:slim_excludes.json")),
    "_linux_arm64_gnu_sysroot": attr.label(default = Label("@linux_arm64_gnu_sysroot//:sysroot")),
    "_linux_arm64_musl_sysroot": attr.label(default = Label("@linux_arm64_musl_sysroot//:sysroot")),
    "_linux_x86_64_gnu_sysroot": attr.label(default = Label("@linux_x86_64_gnu_sysroot//:sysroot")),
}

_ndk_tools_repo = repository_rule(
    implementation = _ndk_tools_repo_impl,
    attrs = _COMMON_ATTRS,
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
        integrity = attr.string(mandatory = True),
        _extract_script = attr.label(default = Label("//bazel/toolchains/ndk:extract_linux_ndk.py")),
        _archive_extract = attr.label(default = Label("//bazel/toolchains:archive_extract.py")),
    ),
    environ = [
        "ANDROID_NDK_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
    ],
)

def _resolve_linux_ndk_from_sdk_xml(mctx, ndk_version):
    mctx.download(url = ANDROID_SDK_REPO_XML, output = "_android_sdk_repo.xml")
    xml_txt = mctx.read("_android_sdk_repo.xml")
    meta = resolve_sdk_xml_archive(xml_txt, "ndk;" + ndk_version, "linux")
    dl = mctx.download(url = meta["url"], output = "_ndk_linux_probe.zip")
    return {
        "url": meta["url"],
        "sha1": meta["sha1"],
        "integrity": dl.integrity,
    }

def _ndk_tools_impl(mctx):
    ndk_version = ANDROID_NDK_VERSION

    linux_meta = mctx.facts.get(ndk_version)
    if not linux_meta:
        linux_meta = _resolve_linux_ndk_from_sdk_xml(mctx, ndk_version)
    elif not linux_meta.get("integrity"):
        dl = mctx.download(url = linux_meta["url"], output = "_ndk_linux_probe.zip")
        linux_meta = dict(linux_meta, integrity = dl.integrity)

    _ndk_tools_repo(name = "ndk_tools")
    _ndk_linux_x86_64_repo(
        name = "ndk_tools_linux_x86_64",
        ndk_version = ndk_version,
        url = linux_meta["url"],
        sha1 = linux_meta["sha1"],
        integrity = linux_meta["integrity"],
    )
    return mctx.extension_metadata(
        reproducible = True,
        facts = {ndk_version: linux_meta},
    )

ndk_tools = module_extension(
    implementation = _ndk_tools_impl,
)
