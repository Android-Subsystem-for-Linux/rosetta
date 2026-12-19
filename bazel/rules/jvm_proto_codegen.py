"""Generates Java Protobuf, gRPC Java, and gRPC Kotlin srcjars via protoc."""

from __future__ import annotations

import argparse
import os
import subprocess
import tempfile

from bazel.rules.pack_zip import pack_directory


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protoc", required=True)
    parser.add_argument("--grpc-java", default="")
    parser.add_argument("--grpc-kt", default="")
    parser.add_argument("--java-out", required=True)
    parser.add_argument("--kt-out", default="")
    parser.add_argument("--include", action="append", default=[])
    parser.add_argument("protos", nargs="+")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory() as td:
        jdir = os.path.join(td, "java")
        os.makedirs(jdir)
        cmd: list[str] = [args.protoc]
        for inc in args.include:
            cmd.append(f"-I{inc}")
        cmd.append(f"--java_out={jdir}")
        kdir = ""
        if args.kt_out:
            kdir = os.path.join(td, "kt")
            os.makedirs(kdir)
            cmd.extend(
                [
                    f"--plugin=protoc-gen-grpc-java={os.path.abspath(args.grpc_java)}",
                    f"--plugin=protoc-gen-grpc-kt={os.path.abspath(args.grpc_kt)}",
                    f"--grpc-java_out={jdir}",
                    f"--grpc-kt_out={kdir}",
                ]
            )
        cmd.extend(args.protos)
        subprocess.run(cmd, check=True)
        pack_directory(jdir, args.java_out)
        if args.kt_out:
            pack_directory(kdir, args.kt_out)


if __name__ == "__main__":
    main()
