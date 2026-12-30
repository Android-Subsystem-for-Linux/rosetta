"""Dynamic xcrun-based macOS host C/C++ toolchain repository rule (zero LaunchServices dependency)."""

def _xcrun(rctx, xcrun, args):
    res = rctx.execute([xcrun] + args)
    if res.return_code != 0:
        fail("xcrun {} failed:\n{}".format(" ".join(args), res.stderr))
    return res.stdout.strip()

def _dedupe_existing(rctx, paths):
    out = []
    seen = {}
    for p in paths:
        if p and p not in seen and rctx.path(p).exists:
            seen[p] = True
            out.append(p)
    return out

def _macos_cc_repo_impl(rctx):
    if not rctx.os.name.startswith("mac os"):
        rctx.file("BUILD.bazel", 'package(default_visibility = ["//visibility:public"])\n', executable = False)
        return

    xcrun = rctx.which("xcrun")
    if not xcrun:
        fail("xcrun not found on macOS host; install Xcode or Command Line Tools.")

    sdk_path = _xcrun(rctx, xcrun, ["--show-sdk-path"])
    sdk_real = str(rctx.path(sdk_path).realpath)
    tools = {
        name: _xcrun(rctx, xcrun, ["--find", tool])
        for name, tool in (
            ("ar", "ar"),
            ("cpp", "clang++"),
            ("gcc", "clang"),
            ("ld", "ld"),
            ("nm", "nm"),
            ("objdump", "objdump"),
            ("strip", "strip"),
        )
    }

    res_dir = rctx.execute([tools["gcc"], "-print-resource-dir"])
    resource_dir = res_dir.stdout.strip() if res_dir.return_code == 0 else ""
    toolchain_usr = str(rctx.path(tools["gcc"]).dirname.dirname)

    sdk_roots = [sdk_path] + ([sdk_real] if sdk_real != sdk_path else [])
    candidate_dirs = []
    for root in sdk_roots:
        candidate_dirs.extend([
            root + "/usr/include/c++/v1",
            root + "/usr/include",
            root + "/System/Library/Frameworks",
            root + "/System/Library/SubFrameworks",
            root + "/Library/Frameworks",
        ])
    if resource_dir:
        candidate_dirs.append(resource_dir + "/include")
    candidate_dirs.extend([
        toolchain_usr + "/include/c++/v1",
        toolchain_usr + "/include",
    ])
    builtin_dirs = _dedupe_existing(rctx, candidate_dirs)

    is_arm64 = rctx.os.arch.lower() in ("aarch64", "arm64")
    target_cpu = "darwin_arm64" if is_arm64 else "darwin_x86_64"
    target_triple = "arm64-apple-macosx" if is_arm64 else "x86_64-apple-macosx"

    rctx.file(
        "BUILD.bazel",
        content = """load("@rules_cc//cc:defs.bzl", "cc_toolchain")
load("{config_bzl}", "macos_cc_toolchain_config")

package(default_visibility = ["//visibility:public"])

filegroup(name = "empty", srcs = [])

macos_cc_toolchain_config(
    name = "cc_toolchain_config",
    builtin_include_directories = {builtin_dirs},
    sdk_path = {sdk_path},
    target_cpu = {target_cpu},
    target_system_name = {target_triple},
    tool_paths = {tool_paths},
)

cc_toolchain(
    name = "cc_toolchain",
    all_files = ":empty",
    ar_files = ":empty",
    as_files = ":empty",
    compiler_files = ":empty",
    dwp_files = ":empty",
    linker_files = ":empty",
    objcopy_files = ":empty",
    strip_files = ":empty",
    supports_param_files = False,
    toolchain_config = ":cc_toolchain_config",
    toolchain_identifier = "macos-xcrun-clang",
)
""".format(
            config_bzl = str(rctx.attr._config_bzl),
            builtin_dirs = json.encode_indent(builtin_dirs, indent = "    "),
            sdk_path = json.encode(sdk_path),
            target_cpu = json.encode(target_cpu),
            target_triple = json.encode(target_triple),
            tool_paths = json.encode_indent(tools, indent = "    "),
        ),
        executable = False,
    )

_macos_cc_repo = repository_rule(
    implementation = _macos_cc_repo_impl,
    attrs = {
        "_config_bzl": attr.label(default = Label("//bazel/toolchains/macos_cc:macos_cc_toolchain_config.bzl")),
    },
    environ = [
        "DEVELOPER_DIR",
        "SDKROOT",
    ],
    local = True,
)

def _macos_cc_ext_impl(mctx):
    _macos_cc_repo(name = "macos_cc")
    return mctx.extension_metadata(reproducible = True)

macos_cc = module_extension(
    implementation = _macos_cc_ext_impl,
)
