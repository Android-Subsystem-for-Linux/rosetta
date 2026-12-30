"""Bazel rule generating a Kotlin `.srcjar` of built-in Vulkan driver versions from `meta.json`."""

load("//bazel/rules:py_toolchain.bzl", "EXEC_PYTHON_ATTR", "resolve_exec_py3")

_CODEGEN_PY = """\
import json, sys, zipfile
from pathlib import Path

pkg, obj, out_path, *specs = sys.argv[1:]
entries = []
for spec in specs:
    key, meta_path = spec.split("=", 1)
    data = json.loads(Path(meta_path).read_text(encoding="utf-8"))
    ver = str(data.get("driverVersion") or data.get("version") or "").strip()
    if not ver:
        raise ValueError(f"Missing driverVersion/version in {meta_path}")
    entries.append((key, ver))
entries.sort()

def esc(s):
    return s.replace("\\\\", "\\\\\\\\").replace('"', '\\\\"').replace("$", "\\\\$")

lines = [
    f"package {pkg}",
    "",
    f"/** Generated build-time Vulkan driver version manifest ({len(entries)} entries). */",
    f"object {obj} {{",
    "    val VERSIONS: Map<String, String> = mapOf(",
]
for key, ver in entries:
    lines.append(f'        "{esc(key)}" to "{esc(ver)}",')
lines.extend(["    )", "}"])
source = "\\n".join(lines) + "\\n"
rel = f"{pkg.replace('.', '/')}/{obj}.kt"
with zipfile.ZipFile(out_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    zi = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
    zf.writestr(zi, source.encode("utf-8"), compress_type=zipfile.ZIP_DEFLATED)
"""

def _driver_version_manifest_srcjar_impl(ctx):
    py3 = resolve_exec_py3(ctx)
    out_srcjar = ctx.actions.declare_file(ctx.attr.name + ".srcjar")

    inputs = []
    args = ctx.actions.args()
    args.add("-c", _CODEGEN_PY)
    args.add(ctx.attr.package_name)
    args.add(ctx.attr.object_name)
    args.add(out_srcjar.path)

    for target, key in sorted(ctx.attr.meta_files.items(), key = lambda kv: kv[1]):
        files = target.files.to_list()
        if len(files) != 1:
            fail(
                "driver_version_manifest_srcjar meta_files key %s must produce 1 file, got %d" % (
                    target.label,
                    len(files),
                ),
            )
        f = files[0]
        inputs.append(f)
        args.add("%s=%s" % (key, f.path))

    ctx.actions.run(
        mnemonic = "DriverVersionManifestSrcjar",
        progress_message = "Generating Vulkan driver version manifest %s.%s (%d entries)" % (
            ctx.attr.package_name,
            ctx.attr.object_name,
            len(ctx.attr.meta_files),
        ),
        executable = py3.executable,
        arguments = [args],
        inputs = inputs,
        tools = [py3.files],
        outputs = [out_srcjar],
    )
    return [DefaultInfo(files = depset([out_srcjar]))]

driver_version_manifest_srcjar = rule(
    implementation = _driver_version_manifest_srcjar_impl,
    attrs = dict(
        EXEC_PYTHON_ATTR,
        meta_files = attr.label_keyed_string_dict(
            mandatory = True,
            allow_files = True,
        ),
        object_name = attr.string(mandatory = True),
        package_name = attr.string(mandatory = True),
    ),
)
