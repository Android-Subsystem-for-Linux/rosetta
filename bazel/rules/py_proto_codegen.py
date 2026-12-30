"""Generates Python protobuf messages, .pyi stubs, and grpclib services via protoc."""

from __future__ import annotations

import argparse
import os
import subprocess


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protoc", required=True)
    parser.add_argument("--grpclib-plugin", required=True)
    parser.add_argument("--descriptor-set-in", default="")
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("protos", nargs="+")
    args = parser.parse_args()

    out_dir: str = args.out_dir
    os.makedirs(out_dir, exist_ok=True)
    plugin_path = os.path.abspath(args.grpclib_plugin)

    cmd: list[str] = [args.protoc, *(f"-I{inc}" for inc in args.include)]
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
