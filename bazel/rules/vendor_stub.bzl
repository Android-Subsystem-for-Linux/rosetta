"""Macro generating an Android ARM64 vendor-partition stub .so solely for android_elf_audit."""

load("@bazel_skylib//rules:copy_file.bzl", "copy_file")
load("@rules_cc//cc:defs.bzl", "cc_binary")

def vendor_native_stub(name, soname, symbols, symbol_version = "", visibility = None):
    """Emits a minimal 16 KB-aligned stub shared library named `soname` exporting `symbols`.

    Intended exclusively for `android_elf_audit(extra_providers = [...])` when an APK ships prebuilt
    vendor libraries linking against device-provided public vendor libraries declared via
    `<uses-native-library android:required="false"/>` (never packaged into any APK).
    """
    src_name = name + "_stub_src"
    src_file = name + "_stub.c"
    bin_name = "_" + name + "_bin"
    sorted_syms = sorted(set(symbols))
    lines = ["void %s(void) {}" % sym for sym in sorted_syms]
    native.genrule(
        name = src_name,
        outs = [src_file],
        cmd = "cat > $@ <<'EOF'\n" + "\n".join(lines) + "\nEOF\n",
    )

    linkopts = [
        "-Wl,-soname," + soname,
        "-Wl,-z,max-page-size=16384",
    ]
    additional_linker_inputs = []
    if symbol_version:
        map_name = name + "_version_script"
        map_file = name + ".map"
        map_lines = [symbol_version + " {", "  global:"] + [
            "    %s;" % sym
            for sym in sorted_syms
        ] + ["};"]
        native.genrule(
            name = map_name,
            outs = [map_file],
            cmd = "cat > $@ <<'EOF'\n" + "\n".join(map_lines) + "\nEOF\n",
        )
        linkopts.append("-Wl,--version-script=$(execpath :%s)" % map_name)
        additional_linker_inputs.append(":" + map_name)

    cc_binary(
        name = bin_name,
        srcs = [":" + src_name],
        additional_linker_inputs = additional_linker_inputs,
        copts = [
            "-fPIC",
            "-O2",
            "-fvisibility=default",
        ],
        linkopts = linkopts,
        linkshared = True,
        target_compatible_with = [
            "@platforms//os:android",
            "@platforms//cpu:aarch64",
        ],
        visibility = ["//visibility:private"],
    )

    copy_file(
        name = name,
        src = ":" + bin_name,
        out = soname,
        allow_symlink = True,
        target_compatible_with = [
            "@platforms//os:android",
            "@platforms//cpu:aarch64",
        ],
        visibility = visibility,
    )
