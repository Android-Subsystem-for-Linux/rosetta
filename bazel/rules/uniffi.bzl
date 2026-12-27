"""Unified Bazel rule generating UniFFI Kotlin bindings from an unstripped Rust cdylib."""

load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load(":srcjar.bzl", "dir_to_srcjar")
load(":transitions.bzl", "android_arm64_artifact")

def uniffi_android_library(name, src_dir, custom_package, visibility = ["//visibility:private"]):
    """Compile generated bindings separately from the consumer's handwritten sources."""
    android_arm64_artifact(
        name = name + "_dir",
        src = src_dir,
        visibility = ["//visibility:private"],
    )
    dir_to_srcjar(
        name = name + "_srcjar",
        src_dir = ":" + name + "_dir",
        visibility = ["//visibility:private"],
    )
    kt_android_library(
        name = name,
        srcs = [":" + name + "_srcjar"],
        custom_package = custom_package,
        kotlinc_opts = "//bazel/toolchains/kotlin:generated_kotlinc_options",
        visibility = visibility,
        deps = [
            "@android_maven//:androidx_annotation_annotation",
            "@android_maven//:net_java_dev_jna_jna",
            "@android_maven//:org_jetbrains_kotlinx_kotlinx_coroutines_core",
        ],
    )

def _uniffi_kotlin_bindings_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add(ctx.file.library)
    args.add(ctx.file.config)
    args.add_all([out_dir], expand_directories = False)

    ctx.actions.run(
        executable = ctx.executable._bindgen,
        arguments = [args],
        inputs = depset(direct = [ctx.file.library, ctx.file.config]),
        outputs = [out_dir],
        mnemonic = "UniFFIKotlinBindings",
        progress_message = "Generating UniFFI Kotlin bindings %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out_dir]))]

uniffi_kotlin_bindings = rule(
    implementation = _uniffi_kotlin_bindings_impl,
    attrs = {
        "library": attr.label(mandatory = True, allow_single_file = True),
        "config": attr.label(mandatory = True, allow_single_file = True),
        "_bindgen": attr.label(
            default = Label("//tools/uniffi-bindgen:uniffi-bindgen-local"),
            executable = True,
            cfg = "exec",
        ),
    },
)
