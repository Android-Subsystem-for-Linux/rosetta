"""Generic project-agnostic Android multi-process virtual Service slot manifest rules."""

load("@rules_android//android:rules.bzl", "android_library")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

def _generate_process_slots_impl(ctx):
    manifest_out = ctx.actions.declare_file(ctx.attr.name + "_manifest.xml")
    srcjar_out = ctx.actions.declare_file(ctx.attr.name + "_consts.srcjar")
    py3 = resolve_exec_py3(ctx)

    args = ctx.actions.args()
    args.add(ctx.file._codegen.path)
    args.add("--package-name", ctx.attr.package_name)
    args.add("--object-name", ctx.attr.object_name)
    args.add("--component-prefix", ctx.attr.component_prefix)
    args.add("--process-prefix", ctx.attr.process_prefix)
    args.add("--count", str(ctx.attr.count))
    args.add("--manifest-out", manifest_out.path)
    args.add("--srcjar-out", srcjar_out.path)

    ctx.actions.run(
        mnemonic = "ProcessSlotManifest",
        progress_message = "Generating %d virtual Service slots for %%{label}" % ctx.attr.count,
        executable = py3.executable,
        arguments = [args],
        inputs = [ctx.file._codegen],
        tools = [py3.files],
        outputs = [manifest_out, srcjar_out],
    )
    return [
        DefaultInfo(files = depset([manifest_out, srcjar_out])),
        OutputGroupInfo(
            manifest = depset([manifest_out]),
            srcjar = depset([srcjar_out]),
        ),
    ]

_generate_process_slots = rule(
    implementation = _generate_process_slots_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        package_name = attr.string(mandatory = True),
        object_name = attr.string(mandatory = True),
        component_prefix = attr.string(mandatory = True),
        process_prefix = attr.string(mandatory = True),
        count = attr.int(mandatory = True),
        _codegen = attr.label(
            default = Label("//bazel/rules:process_manifest_codegen.py"),
            allow_single_file = True,
        ),
    ),
)

def process_slot_manifest(
        name,
        package_name,
        object_name,
        component_prefix,
        process_prefix,
        count,
        visibility = ["//visibility:private"]):
    """Declares a manifest-exporting library and Kotlin constants library for virtual Service slots.

    Creates:
      - `<name>_manifest`: pure manifest `android_library` exporting `<count>` non-exported
        `<service>` declarations with distinct `:process_prefix<N>` processes.
      - `<name>_consts`: standalone `kt_android_library` containing `<package_name>.<object_name>`
        with `COUNT`, `CLASS_PREFIX`, and `PROCESS_PREFIX`.
    """
    gen_name = name + "_gen"
    _generate_process_slots(
        name = gen_name,
        component_prefix = component_prefix,
        count = count,
        object_name = object_name,
        package_name = package_name,
        process_prefix = process_prefix,
        visibility = ["//visibility:private"],
    )
    native.filegroup(
        name = name + "_manifest_xml",
        srcs = [":" + gen_name],
        output_group = "manifest",
        visibility = ["//visibility:private"],
    )
    native.filegroup(
        name = name + "_consts_srcjar",
        srcs = [":" + gen_name],
        output_group = "srcjar",
        visibility = ["//visibility:private"],
    )
    android_library(
        name = name + "_manifest",
        custom_package = package_name + ".generated_slots_manifest",
        exports_manifest = 1,
        manifest = ":" + name + "_manifest_xml",
        visibility = visibility,
    )
    kt_android_library(
        name = name + "_consts",
        srcs = [":" + name + "_consts_srcjar"],
        custom_package = package_name + ".generated_slots_consts",
        kotlinc_opts = "//bazel/toolchains/kotlin:generated_kotlinc_options",
        visibility = visibility,
    )
