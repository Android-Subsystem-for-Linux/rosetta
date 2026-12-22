"""Deterministic single-layer OCI image tar + metadata JSON built on rules_oci."""

load("@rules_oci//oci:defs.bzl", _rules_oci_image = "oci_image")
load(":py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_DEFAULT_CREATED = "1970-01-01T00:00:00Z"

def _oci_layer_zst_impl(ctx):
    out_layer = ctx.actions.declare_file(ctx.label.name + ".tar.zst")
    spec_file = ctx.actions.declare_file(ctx.label.name + ".layer_spec.json")
    directories = [[k, int(ctx.attr.directories[k], 8)] for k in sorted(ctx.attr.directories.keys())]
    files = [[k, ctx.attr.files[k]] for k in sorted(ctx.attr.files.keys())]

    ctx.actions.write(
        output = spec_file,
        content = json.encode({
            "program_path": ctx.attr.program_path,
            "directories": directories,
            "files": files,
        }),
    )

    py3 = resolve_exec_py3(ctx)
    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("layer")
    args.add(spec_file)
    args.add(ctx.file.program)
    args.add(ctx.file.ca_certs)
    args.add(ctx.executable._zstd)
    args.add(out_layer)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = [
            ctx.file._script,
            ctx.file._pack_tar,
            spec_file,
            ctx.file.program,
            ctx.file.ca_certs,
        ]),
        env = {"PYTHONPATH": "."},
        tools = [ctx.executable._zstd, py3.files],
        outputs = [out_layer],
        mnemonic = "OciLayerZst",
        progress_message = "Compressing deterministic OCI layer %s" % ctx.label,
    )
    return [DefaultInfo(files = depset([out_layer]))]

_oci_layer_zst = rule(
    implementation = _oci_layer_zst_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        program = attr.label(mandatory = True, allow_single_file = True),
        program_path = attr.string(mandatory = True),
        ca_certs = attr.label(mandatory = True, allow_single_file = True),
        directories = attr.string_dict(mandatory = True),
        files = attr.string_dict(),
        _script = attr.label(
            default = Label("//bazel/rules:oci_image.py"),
            allow_single_file = True,
        ),
        _pack_tar = attr.label(
            default = Label("//bazel/rules:pack_tar.py"),
            allow_single_file = True,
        ),
        _zstd = attr.label(
            default = Label("@zstd//:zstd_cli"),
            executable = True,
            cfg = "exec",
        ),
    ),
)

def _oci_created_impl(ctx):
    created_file = ctx.actions.declare_file(ctx.label.name + ".created.txt")
    if ctx.attr.created_status_key:
        py3 = resolve_exec_py3(ctx)
        ctx.actions.run(
            executable = py3.executable,
            arguments = [
                ctx.file._extract_status_script.path,
                "--no-newline",
                ctx.info_file.path,
                ctx.attr.created_status_key,
                _DEFAULT_CREATED,
                created_file.path,
            ],
            inputs = [ctx.file._extract_status_script, ctx.info_file],
            tools = [py3.files],
            outputs = [created_file],
            mnemonic = "OciImageCreated",
            progress_message = "Extracting OCI image timestamp %s" % ctx.label,
        )
    else:
        ctx.actions.write(output = created_file, content = _DEFAULT_CREATED)
    return [DefaultInfo(files = depset([created_file]))]

_oci_created = rule(
    implementation = _oci_created_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        created_status_key = attr.string(default = ""),
        _extract_status_script = attr.label(
            default = Label("//bazel/rules:extract_status_key.py"),
            allow_single_file = True,
        ),
    ),
)

def _oci_export_impl(ctx):
    out_tar = ctx.actions.declare_file(ctx.attr.tar_out)
    out_json = ctx.actions.declare_file(ctx.attr.json_out)
    py3 = resolve_exec_py3(ctx)

    args = ctx.actions.args()
    args.add(ctx.file._script)
    args.add("export")
    args.add(ctx.file.image.path)
    args.add(ctx.attr.image_name)
    args.add(out_tar)
    args.add(out_json)

    ctx.actions.run(
        executable = py3.executable,
        arguments = [args],
        inputs = depset(direct = [ctx.file._script, ctx.file._pack_tar, ctx.file.image]),
        env = {"PYTHONPATH": "."},
        tools = [py3.files],
        outputs = [out_tar, out_json],
        mnemonic = "OciImageExport",
        progress_message = "Exporting OCI layout tar and metadata %s" % ctx.label,
    )
    return [
        DefaultInfo(files = depset([out_tar, out_json])),
        OutputGroupInfo(
            tar = depset([out_tar]),
            json = depset([out_json]),
        ),
    ]

_oci_export = rule(
    implementation = _oci_export_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        image = attr.label(mandatory = True, allow_single_file = True),
        image_name = attr.string(mandatory = True),
        tar_out = attr.string(mandatory = True),
        json_out = attr.string(mandatory = True),
        _script = attr.label(
            default = Label("//bazel/rules:oci_image.py"),
            allow_single_file = True,
        ),
        _pack_tar = attr.label(
            default = Label("//bazel/rules:pack_tar.py"),
            allow_single_file = True,
        ),
    ),
)

def oci_image(
        name,
        image_name,
        program,
        program_path,
        ca_certs,
        directories,
        tar_out,
        json_out,
        files = {},
        environment = [],
        exposed_ports = [],
        volumes = [],
        working_directory = "/",
        created_status_key = "",
        tags = [],
        visibility = None):
    """Build a deterministic single-layer linux/arm64 OCI image using @rules_oci."""
    layer_name = name + "_layer"
    created_name = name + "_created"
    layout_name = name + "_layout"
    internal_tags = tags if "manual" in tags else tags + ["manual"]

    _oci_layer_zst(
        name = layer_name,
        program = program,
        program_path = program_path,
        ca_certs = ca_certs,
        directories = directories,
        files = files,
        tags = internal_tags,
        visibility = ["//visibility:private"],
    )
    _oci_created(
        name = created_name,
        created_status_key = created_status_key,
        tags = internal_tags,
        visibility = ["//visibility:private"],
    )
    env_dict = {}
    for entry in environment:
        key, sep, val = entry.partition("=")
        if not sep:
            fail("environment entry must be KEY=VALUE, got %r" % entry)
        env_dict[key] = val
    _rules_oci_image(
        name = layout_name,
        architecture = "arm64",
        cmd = ["/" + program_path],
        created = ":" + created_name,
        env = env_dict,
        exposed_ports = exposed_ports,
        os = "linux",
        tags = internal_tags,
        tars = [":" + layer_name],
        visibility = ["//visibility:private"],
        volumes = volumes,
        workdir = working_directory,
    )
    _oci_export(
        name = name,
        image = ":" + layout_name,
        image_name = image_name,
        json_out = json_out,
        tags = tags,
        tar_out = tar_out,
        visibility = visibility,
    )
