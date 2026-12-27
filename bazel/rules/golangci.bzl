"""Hermetic Bazel test rule for gofmt + pinned golangci-lint via rules_go GoPkgInfo."""

load("@io_bazel_rules_go//go:def.bzl", "GoArchive", "go_context", "go_rule")
load("@io_bazel_rules_go//go/tools/gopackagesdriver:aspect.bzl", "GoPkgInfo", "go_pkg_info_aspect")

_GO_GENERATED_SUFFIXES = (
    "_state_autogen.go",
    "abi_generated.go",
    "dbus_generated.go",
    ".pb.go",
)

def _is_generated_go(basename):
    for suffix in _GO_GENERATED_SUFFIXES:
        if basename.endswith(suffix):
            return True
    return False

def _golangci_transition_impl(settings, attr):
    platform = settings["//command_line_option:platforms"] if attr.host else "//bazel/platforms:android_arm64_api29"
    return {
        "//command_line_option:platforms": platform,
        "@io_bazel_rules_go//go/config:export_stdlib": True,
        "@io_bazel_rules_go//go/config:tags": list(attr.gotags),
    }

_golangci_transition = transition(
    implementation = _golangci_transition_impl,
    inputs = ["//command_line_option:platforms"],
    outputs = [
        "//command_line_option:platforms",
        "@io_bazel_rules_go//go/config:export_stdlib",
        "@io_bazel_rules_go//go/config:tags",
    ],
)

def _golangci_lint_test_impl(ctx):
    go = go_context(ctx)

    pkg_jsons = []
    compiled_go_files = []
    export_files = []
    stdlib_json = None
    stdlib_cache_dirs = []
    root_ids = []
    auto_format_srcs = []

    for target in ctx.attr.targets:
        if GoArchive in target:
            arc = target[GoArchive]
            root_ids.append(str(arc.data.label))
            for f in arc.data.srcs:
                if f.is_source and f.extension == "go" and not _is_generated_go(f.basename):
                    auto_format_srcs.append(f)
        if GoPkgInfo in target:
            info = target[GoPkgInfo]
            pkg_jsons.append(info.pkg_json_files)
            compiled_go_files.append(info.compiled_go_files)
            export_files.append(info.export_files)
            if not stdlib_json and info.stdlib_json_file:
                stdlib_json = info.stdlib_json_file
            if info.stdlib_cache_dir:
                stdlib_cache_dirs.append(info.stdlib_cache_dir)

    if not stdlib_json:
        fail("golangci_lint_test could not obtain stdlib_json_file from targets")

    all_pkg_jsons = depset(transitive = pkg_jsons).to_list()
    all_compiled = depset(transitive = compiled_go_files).to_list()
    all_exports = depset(transitive = export_files).to_list()
    all_stdlib_cache = depset(transitive = stdlib_cache_dirs).to_list()
    sdk_srcs = go.sdk.srcs.to_list()

    # Map execroot paths (as emitted in pkg.json / stdlib.pkg.json) to runfiles short_paths.
    path_map = {}
    for f in all_compiled + all_exports + all_stdlib_cache + sdk_srcs:
        path_map[f.path] = f.short_path

    # Also map the go_sdk root directory so any stdlib file under external/<sdk>/src resolves cleanly.
    path_map[go.sdk.root_file.dirname] = go.sdk.root_file.short_path.rsplit("/", 1)[0]

    golangci_bin = ctx.toolchains[Label("//bazel/toolchains/golangci:toolchain_type")].binary
    gofmt_files = [f for f in go.sdk.tools.to_list() if f.basename in ("gofmt", "gofmt.exe")]
    if not gofmt_files:
        fail("Go SDK tools missing gofmt binary")
    gofmt_bin = gofmt_files[0]

    goos = go.mode.goos if ctx.attr.host else "android"
    goarch = go.mode.goarch if ctx.attr.host else "arm64"
    format_files = depset(direct = auto_format_srcs + ctx.files.format_srcs).to_list()
    manifest_file = ctx.actions.declare_file(ctx.label.name + ".manifest.json")
    ctx.actions.write(
        output = manifest_file,
        content = json.encode({
            "golangci_bin": golangci_bin.short_path,
            "gofmt_bin": gofmt_bin.short_path,
            "go_bin_dir": go.sdk.go.short_path.rsplit("/", 1)[0],
            "config_path": ctx.file.config.short_path,
            "goos": goos,
            "goarch": goarch,
            "build_tags": list(ctx.attr.gotags),
            "stdlib_json": stdlib_json.short_path,
            "pkg_jsons": [f.short_path for f in all_pkg_jsons],
            "root_ids": root_ids,
            "format_files": [f.short_path for f in format_files],
            "path_map": path_map,
        }),
    )

    launcher = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = launcher,
        content = """#!/bin/sh
set -eu
exec "{driver}" -run-manifest "{manifest}"
""".format(
            driver = ctx.executable._driver.short_path,
            manifest = manifest_file.short_path,
        ),
        is_executable = True,
    )

    runfiles_files = depset(
        direct = [
            manifest_file,
            ctx.file.config,
            golangci_bin,
            gofmt_bin,
            go.sdk.go,
            stdlib_json,
        ] + format_files,
        transitive = pkg_jsons + compiled_go_files + export_files + stdlib_cache_dirs + [go.sdk.srcs, go.sdk.tools],
    )
    runfiles = ctx.runfiles(transitive_files = runfiles_files).merge(
        ctx.attr._driver[DefaultInfo].default_runfiles,
    )

    return [DefaultInfo(executable = launcher, runfiles = runfiles)]

golangci_lint_test = go_rule(
    implementation = _golangci_lint_test_impl,
    test = True,
    attrs = {
        "targets": attr.label_list(
            mandatory = True,
            cfg = _golangci_transition,
            aspects = [go_pkg_info_aspect],
        ),
        "config": attr.label(
            mandatory = True,
            allow_single_file = True,
        ),
        "format_srcs": attr.label_list(
            allow_files = [".go"],
        ),
        "gotags": attr.string_list(default = []),
        "host": attr.bool(default = False),
        "_driver": attr.label(
            default = Label("//tools/golangci-driver:golangci_driver_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    toolchains = [Label("//bazel/toolchains/golangci:toolchain_type")],
)
