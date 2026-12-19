"""Generates Python protobuf messages, .pyi stubs, and grpclib services via protoc."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import tempfile


def _write_grpclib_plugin(tmp_dir: str, py_exe: str, roots: list[str]) -> str:
    plugin_py = os.path.join(tmp_dir, "plugin_entry.py")
    with open(plugin_py, "w", encoding="utf-8") as f:
        f.write(
            "import os, sys\n"
            "os.environ['PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION'] = 'python'\n"
            "os.environ['MULTIDICT_NO_EXTENSIONS'] = '1'\n"
            f"sys.path[:0] = {roots!r}\n"
            "from grpclib.plugin.main import main\n"
            "main()\n"
        )
    if os.name == "nt":
        plugin_path = os.path.join(tmp_dir, "protoc-gen-grpclib_python.bat")
        with open(plugin_path, "w", encoding="utf-8") as f:
            f.write(f'@"{py_exe}" -I "{plugin_py}" %*\r\n')
        return plugin_path

    plugin_path = os.path.join(tmp_dir, "protoc-gen-grpclib_python")
    with open(plugin_path, "w", encoding="utf-8") as f:
        f.write(f'#!/bin/sh\nexec "{py_exe}" -I "{plugin_py}" "$@"\n')
    os.chmod(plugin_path, 0o755)
    return plugin_path


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protoc", required=True)
    parser.add_argument("--descriptor-set-in", default="")
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("--plugin-root", action="append", default=[])
    parser.add_argument("protos", nargs="+")
    args = parser.parse_args()

    out_dir: str = args.out_dir
    os.makedirs(out_dir, exist_ok=True)
    py_exe = os.path.abspath(sys.executable)
    roots = [os.path.abspath(p) for p in args.plugin_root]

    with tempfile.TemporaryDirectory(prefix="protoc-grpclib-") as tmp:
        plugin_path = _write_grpclib_plugin(tmp, py_exe, roots)
        cmd: list[str] = [args.protoc]
        for inc in args.include:
            cmd.append(f"-I{inc}")
        if args.descriptor_set_in:
            cmd.append(f"--descriptor_set_in={args.descriptor_set_in}")
        cmd.extend(
            [
                f"--plugin=protoc-gen-grpclib_python={plugin_path}",
                f"--python_out={out_dir}",
                f"--pyi_out={out_dir}",
                f"--grpclib_python_out={out_dir}",
            ]
        )
        cmd.extend(args.protos)
        subprocess.run(cmd, check=True)

    for dirpath, _, _ in os.walk(out_dir):
        if dirpath == out_dir:
            continue
        init_file = os.path.join(dirpath, "__init__.py")
        if not os.path.exists(init_file):
            with open(init_file, "wb") as f:
                f.write(b"")


if __name__ == "__main__":
    main()
