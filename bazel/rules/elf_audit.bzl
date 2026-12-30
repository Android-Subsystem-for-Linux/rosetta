"""ELF dynamic import/export/ABI audit gates using pyelftools."""

load("//bazel/toolchains:android_versions.bzl", "ANDROID_MIN_SDK")

def _android_elf_audit_impl(ctx):
    stamp = ctx.actions.declare_file(ctx.label.name + ".ok")
    spec = ctx.actions.declare_file(ctx.label.name + ".spec.json")
    ndk = ctx.toolchains["//bazel/toolchains/ndk:tools_toolchain_type"].ndk

    out_elf = ctx.file.elf
    expected_soname = ""
    if ctx.attr.out:
        out_elf = ctx.actions.declare_file(ctx.attr.out)
        ctx.actions.symlink(output = out_elf, target_file = ctx.file.elf)
        expected_soname = out_elf.basename

    ctx.actions.write(
        output = spec,
        content = json.encode({
            "api_level": ANDROID_MIN_SDK,
            "elf": ctx.file.elf.path,
            "stubs_dir": ndk.android_min_sdk_libc_stub.dirname,
            "extra_providers": {
                f.basename: f.path
                for f in ctx.files.extra_providers
            },
            "expected_soname": expected_soname,
            "required_exports": list(ctx.attr.required_exports),
            "required_rodata_strings": list(ctx.attr.required_rodata_strings),
            "allow_weak_undefined": ctx.attr.allow_weak_undefined,
        }),
    )

    args = ctx.actions.args()
    args.add("android")
    args.add(spec)
    args.add(stamp)

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = depset(
            direct = [
                ndk.android_min_sdk_libc_stub,
                ctx.file.elf,
                spec,
            ] + ctx.files.extra_providers,
            transitive = [
                ndk.android_min_sdk_stubs,
            ],
        ),
        outputs = [stamp],
        mnemonic = "ElfAudit",
        progress_message = "Auditing Android API %d ELF symbols for %s" % (ANDROID_MIN_SDK, out_elf.basename),
    )
    return [
        DefaultInfo(files = depset([out_elf])),
        OutputGroupInfo(_validation = depset([stamp])),
    ]

android_elf_audit = rule(
    implementation = _android_elf_audit_impl,
    attrs = {
        "elf": attr.label(mandatory = True, allow_single_file = True),
        "out": attr.string(default = ""),
        "extra_providers": attr.label_list(allow_files = True),
        "required_exports": attr.string_list(),
        "required_rodata_strings": attr.string_list(),
        "allow_weak_undefined": attr.bool(default = True),
        "_tool": attr.label(
            default = Label("//bazel/rules:elf_audit_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = [
        "//bazel/toolchains/ndk:tools_toolchain_type",
    ],
)

def _guest_elf_audit_impl(ctx):
    stamp = ctx.actions.declare_file(ctx.label.name + ".ok")
    spec = ctx.actions.declare_file(ctx.label.name + ".spec.json")

    ctx.actions.write(
        output = spec,
        content = json.encode({
            "elf": ctx.file.elf.path,
            "expected_machine": ctx.attr.expected_machine,
            "expected_interp": ctx.attr.expected_interp,
            "expected_rpath": ctx.attr.expected_rpath,
            "expected_rpath_pattern": ctx.attr.expected_rpath_pattern,
            "forbid_runpath": ctx.attr.forbid_runpath,
            "forbid_static_tls": ctx.attr.forbid_static_tls,
            "forbidden_needed_prefixes": list(ctx.attr.forbidden_needed_prefixes),
            "max_glibc_minor": ctx.attr.max_glibc_minor,
        }),
    )

    args = ctx.actions.args()
    args.add("guest")
    args.add(spec)
    args.add(stamp)

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = [ctx.file.elf, spec],
        outputs = [stamp],
        mnemonic = "GuestElfAudit",
        progress_message = "Auditing guest ELF %s" % ctx.file.elf.basename,
    )
    return [
        DefaultInfo(files = depset([ctx.file.elf])),
        OutputGroupInfo(_validation = depset([stamp])),
    ]

guest_elf_audit = rule(
    implementation = _guest_elf_audit_impl,
    attrs = {
        "elf": attr.label(mandatory = True, allow_single_file = True),
        "expected_machine": attr.string(default = "AArch64"),
        "expected_interp": attr.string(default = ""),
        "expected_rpath": attr.string(default = ""),
        "expected_rpath_pattern": attr.string(default = ""),
        "forbid_runpath": attr.bool(default = True),
        "forbid_static_tls": attr.bool(default = False),
        "forbidden_needed_prefixes": attr.string_list(),
        "max_glibc_minor": attr.int(default = 0),
        "_tool": attr.label(
            default = Label("//bazel/rules:elf_audit_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
