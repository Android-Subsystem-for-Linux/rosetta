"""Starlark rules and macros driving //tools/gobind-bazel for Android Go bindings."""

load("@io_bazel_rules_go//go:def.bzl", "GoArchive", "go_binary", "go_context", "go_rule")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load(":elf_audit.bzl", "android_elf_audit")
load(":srcjar.bzl", "dir_to_srcjar")
load(":transitions.bzl", "android_arm64_artifact")

_ANDROID_ARM64 = [
    "@platforms//os:android",
    "@platforms//cpu:aarch64",
]

def _gobind_transition_impl(_settings, attr):
    return {
        "//command_line_option:platforms": "//bazel/platforms:android_arm64_api29",
        "@io_bazel_rules_go//go/config:linkmode": "c-shared",
        "@io_bazel_rules_go//go/config:tags": list(attr.gotags),
    }

_gobind_transition = transition(
    implementation = _gobind_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "@io_bazel_rules_go//go/config:linkmode",
        "@io_bazel_rules_go//go/config:tags",
    ],
)

def _gobind_runtime_java_impl(ctx):
    srcjar = ctx.actions.declare_file(ctx.label.name + ".srcjar")
    proguard = ctx.actions.declare_file(ctx.label.name + "-consumer.pro")

    args = ctx.actions.args()
    args.add("-runtime-only")
    args.add("-seq-java", ctx.file._seq_java.path)
    args.add("-srcjar", srcjar.path)
    args.add("-proguard", proguard.path)

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = [ctx.file._seq_java],
        outputs = [srcjar, proguard],
        mnemonic = "GobindRuntimeJava",
        progress_message = "Generating shared gobind runtime sources",
    )

    return [
        DefaultInfo(files = depset([srcjar])),
        OutputGroupInfo(
            srcjar = depset([srcjar]),
            proguard = depset([proguard]),
        ),
    ]

gobind_runtime_java = rule(
    implementation = _gobind_runtime_java_impl,
    attrs = {
        "_tool": attr.label(
            default = Label("//tools/gobind-bazel:gobind_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_seq_java": attr.label(
            default = Label("@org_golang_x_mobile//bind/java:Seq.java"),
            allow_single_file = True,
        ),
    },
)

def _gobind_generate_impl(ctx):
    go = go_context(ctx)
    stdlib_pkg = go.stdlib.root_file

    go_dir_name = ctx.attr.go_dir or (ctx.label.name + "_gobind_cgo")
    java_dir_name = ctx.attr.java_dir or (ctx.label.name + "_gobind_java")
    proguard_name = ctx.attr.proguard_out or (ctx.label.name + "-gobind-consumer.pro")

    go_outs = [
        ctx.actions.declare_file(go_dir_name + "/go_main.go"),
        ctx.actions.declare_file(go_dir_name + "/seq.go"),
        ctx.actions.declare_file(go_dir_name + "/seq.h"),
        ctx.actions.declare_file(go_dir_name + "/seq_android.c"),
        ctx.actions.declare_file(go_dir_name + "/seq_android.go"),
        ctx.actions.declare_file(go_dir_name + "/seq_android.h"),
        ctx.actions.declare_file(go_dir_name + "/universe.h"),
        ctx.actions.declare_file(go_dir_name + "/universe_android.c"),
        ctx.actions.declare_file(go_dir_name + "/universe_android.h"),
    ]
    for pname in ctx.attr.package_names:
        go_outs.extend([
            ctx.actions.declare_file("{}/go_{}main.go".format(go_dir_name, pname)),
            ctx.actions.declare_file("{}/{}.h".format(go_dir_name, pname)),
            ctx.actions.declare_file("{}/{}_android.c".format(go_dir_name, pname)),
            ctx.actions.declare_file("{}/{}_android.h".format(go_dir_name, pname)),
        ])

    go_dir_path = go_outs[0].dirname
    java_dir = ctx.actions.declare_directory(java_dir_name)
    proguard = ctx.actions.declare_file(proguard_name)

    args = ctx.actions.args()
    args.add("-libname", ctx.attr.lib_name)
    args.add("-javapkg", ctx.attr.java_pkg)
    args.add("-go-dir", go_dir_path)
    args.add("-java-dir", java_dir.path)
    args.add("-proguard", proguard.path)
    args.add("-stdlib-pkg-dir", stdlib_pkg.path)
    args.add("-seq-go-support", ctx.file._seq_go_support.path)
    args.add("-seq-android-c", ctx.file._seq_android_c.path)
    args.add("-seq-android-go", ctx.file._seq_android_go.path)
    args.add("-seq-android-h", ctx.file._seq_android_h.path)
    for tag in ctx.attr.gotags:
        args.add("-tag", tag)

    exports = {}
    export_files = []
    pkg_srcs = []
    for dep in ctx.attr.deps:
        arc = dep[GoArchive]
        src_list = [f for f in arc.data.srcs if f.extension == "go"]
        pkg_srcs.extend(src_list)
        args.add(
            "-pkg",
            "{}={}".format(arc.data.importpath, ",".join([f.path for f in src_list])),
        )
        for item in arc.transitive.to_list():
            if item.importpath and item.export_file and item.importpath not in exports:
                exports[item.importpath] = item.export_file
                export_files.append(item.export_file)

    for imp_path in sorted(exports.keys()):
        args.add("-export", "{}={}".format(imp_path, exports[imp_path].path))

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = depset(
            direct = export_files + pkg_srcs + [
                ctx.file._seq_go_support,
                ctx.file._seq_android_c,
                ctx.file._seq_android_go,
                ctx.file._seq_android_h,
            ],
            transitive = [go.stdlib.libs],
        ),
        outputs = go_outs + [java_dir, proguard],
        mnemonic = "GobindBazel",
        progress_message = "Generating gobind Go/C/H and Java bindings for %s" % ctx.attr.java_pkg,
    )

    return [
        DefaultInfo(files = depset(go_outs)),
        OutputGroupInfo(
            go_srcs = depset(go_outs),
            java = depset([java_dir]),
            proguard = depset([proguard]),
        ),
    ]

gobind_generate = go_rule(
    implementation = _gobind_generate_impl,
    cfg = _gobind_transition,
    attrs = {
        "deps": attr.label_list(mandatory = True, providers = [GoArchive]),
        "package_names": attr.string_list(mandatory = True),
        "java_pkg": attr.string(mandatory = True),
        "lib_name": attr.string(mandatory = True),
        "gotags": attr.string_list(default = []),
        "go_dir": attr.string(default = ""),
        "java_dir": attr.string(default = ""),
        "proguard_out": attr.string(default = ""),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
        "_go_context_data": attr.label(
            default = Label("@io_bazel_rules_go//:go_context_data"),
        ),
        "_tool": attr.label(
            default = Label("//tools/gobind-bazel:gobind_tool"),
            executable = True,
            cfg = "exec",
        ),
        "_seq_go_support": attr.label(
            default = Label("@org_golang_x_mobile//bind:seq.go.support"),
            allow_single_file = True,
        ),
        "_seq_android_c": attr.label(
            default = Label("@org_golang_x_mobile//bind/java:seq_android.c.support"),
            allow_single_file = True,
        ),
        "_seq_android_go": attr.label(
            default = Label("@org_golang_x_mobile//bind/java:seq_android.go.support"),
            allow_single_file = True,
        ),
        "_seq_android_h": attr.label(
            default = Label("@org_golang_x_mobile//bind/java:seq_android.h"),
            allow_single_file = True,
        ),
    },
)

def gobind_native_library(
        name,
        lib_name,
        java_pkg,
        package_names,
        deps,
        gotags = [],
        clinkopts = [],
        extra_providers = [],
        x_defs = {},
        visibility = None):
    """Builds an audited Android arm64 c-shared gobind library and its Java/Kotlin bindings."""
    gobind_generate(
        name = name + "_gobind",
        go_dir = name + "_gobind_cgo",
        gotags = gotags,
        java_dir = name + "_gobind_java",
        java_pkg = java_pkg,
        lib_name = lib_name,
        package_names = package_names,
        proguard_out = name + "-gobind-consumer.pro",
        target_compatible_with = _ANDROID_ARM64,
        visibility = ["//visibility:private"],
        deps = deps,
    )
    native.filegroup(
        name = name + "_java",
        srcs = [":" + name + "_gobind"],
        output_group = "java",
        target_compatible_with = _ANDROID_ARM64,
        visibility = visibility,
    )
    native.filegroup(
        name = name + "_proguard",
        srcs = [":" + name + "_gobind"],
        output_group = "proguard",
        target_compatible_with = _ANDROID_ARM64,
        visibility = visibility,
    )
    go_binary(
        name = name + "_raw",
        srcs = [":" + name + "_gobind"],
        out = name + "_raw.so",
        cgo = True,
        clinkopts = ["-llog", "-lm", "-ldl"] + list(clinkopts),
        copts = ["-D__GOBIND_ANDROID__"],
        gc_linkopts = [
            "-extldflags",
            "-Wl,-soname,lib" + lib_name + ".so",
        ] + select({
            "//bazel/rules:is_opt": [
                "-s",
                "-w",
            ],
            "//conditions:default": [],
        }),
        gotags = gotags,
        linkmode = "c-shared",
        target_compatible_with = _ANDROID_ARM64,
        visibility = ["//visibility:private"],
        x_defs = x_defs,
        deps = list(deps) + [
            "@org_golang_x_mobile//bind/java",
            "@org_golang_x_mobile//bind/seq",
        ],
    )
    android_elf_audit(
        name = name + "_so",
        elf = ":" + name + "_raw",
        extra_providers = extra_providers,
        out = "lib" + lib_name + ".so",
        target_compatible_with = _ANDROID_ARM64,
        visibility = visibility,
    )

def gobind_android_library(
        name,
        custom_package,
        src_dir,
        proguard_spec,
        runtime_dep,
        visibility = None):
    """Compiles generated gobind Java/Kotlin bindings against a shared gobind runtime library."""
    dir_to_srcjar(
        name = name + "_srcjar",
        src_dir = src_dir,
        visibility = ["//visibility:private"],
    )
    android_arm64_artifact(
        name = name + "_proguard",
        src = proguard_spec,
        visibility = ["//visibility:private"],
    )
    kt_android_library(
        name = name,
        srcs = [":" + name + "_srcjar"],
        custom_package = custom_package,
        exports = [runtime_dep],
        kotlinc_opts = "//bazel/toolchains/kotlin:generated_kotlinc_options",
        proguard_specs = [":" + name + "_proguard"],
        visibility = visibility,
        deps = [
            runtime_dep,
            "@android_maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core",
        ],
    )
