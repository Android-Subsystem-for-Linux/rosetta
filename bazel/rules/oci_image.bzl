"""Deterministic single-layer OCI image tar + metadata JSON builder (zero crane/regctl)."""

def _oci_image_impl(ctx):
    out_tar = ctx.actions.declare_file(ctx.attr.tar_out)
    out_json = ctx.actions.declare_file(ctx.attr.json_out)
    spec_file = ctx.actions.declare_file(ctx.label.name + ".oci_spec.json")

    directories = [[k, int(ctx.attr.directories[k], 8)] for k in sorted(ctx.attr.directories.keys())]
    files = [[k, ctx.attr.files[k]] for k in sorted(ctx.attr.files.keys())]

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "image_name": ctx.attr.image_name,
            "program_path": ctx.attr.program_path,
            "created_status_key": ctx.attr.created_status_key,
            "directories": directories,
            "files": files,
            "environment": ctx.attr.environment,
            "exposed_ports": ctx.attr.exposed_ports,
            "volumes": ctx.attr.volumes,
            "working_directory": ctx.attr.working_directory,
        }),
    )

    py_exe = ctx.toolchains["@rules_python//python:toolchain_type"].py3_runtime.interpreter_path
    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add(spec_file)
    args.add(ctx.file.program)
    args.add(ctx.file.ca_certs)
    args.add(ctx.info_file)
    args.add(ctx.executable._zstd)
    args.add(out_tar)
    args.add(out_json)

    ctx.actions.run(
        executable = py_exe,
        arguments = [args],
        inputs = depset(direct = [
            ctx.file._script,
            spec_file,
            ctx.file.program,
            ctx.file.ca_certs,
            ctx.info_file,
        ]),
        tools = [ctx.executable._zstd],
        outputs = [out_tar, out_json],
        mnemonic = "OciImage",
        progress_message = "Packaging deterministic OCI image %s" % ctx.label,
    )
    return [
        DefaultInfo(files = depset([out_tar, out_json])),
        OutputGroupInfo(
            tar = depset([out_tar]),
            json = depset([out_json]),
        ),
    ]

oci_image = rule(
    implementation = _oci_image_impl,
    attrs = {
        "image_name": attr.string(mandatory = True),
        "program": attr.label(mandatory = True, allow_single_file = True),
        "program_path": attr.string(mandatory = True),
        "ca_certs": attr.label(mandatory = True, allow_single_file = True),
        "created_status_key": attr.string(default = ""),
        "directories": attr.string_dict(mandatory = True),
        "files": attr.string_dict(),
        "environment": attr.string_list(),
        "exposed_ports": attr.string_list(),
        "volumes": attr.string_list(),
        "working_directory": attr.string(default = "/"),
        "tar_out": attr.string(mandatory = True),
        "json_out": attr.string(mandatory = True),
        "_script": attr.label(
            default = Label("//bazel/rules:oci_image.py"),
            allow_single_file = True,
        ),
        "_zstd": attr.label(
            default = Label("@zstd//:zstd_cli"),
            executable = True,
            cfg = "exec",
        ),
    },
    toolchains = ["@rules_python//python:toolchain_type"],
)
