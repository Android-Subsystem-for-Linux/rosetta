"""Compiles AIDL interfaces into Java srcjars or Android NDK C++ Binder sources/headers."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import tempfile

from bazel.rules.pack_zip import pack_directory


def _gen_srcjar(
    aidl_bin: str,
    fw_aidl: str,
    includes: list[str],
    srcs: list[str],
    out_jar: str,
) -> None:
    with tempfile.TemporaryDirectory() as td:
        for src in srcs:
            cmd = [aidl_bin, f"-p{fw_aidl}", *(f"-I{inc}" for inc in includes), f"-o{td}", src]
            subprocess.run(cmd, check=True)
        pack_directory(td, out_jar, (".java",))


def _gen_ndk(
    aidl_bin: str,
    min_sdk: str,
    includes: list[str],
    ndk_hdrs: list[str],
    srcs: list[str],
    out_inc: str,
    out_cc: str,
) -> None:
    android_inc = os.path.join(out_inc, "android")
    os.makedirs(android_inc, exist_ok=True)
    for hdr in ndk_hdrs:
        shutil.copyfile(hdr, os.path.join(android_inc, os.path.basename(hdr)))

    with tempfile.TemporaryDirectory() as td_cpp:
        for src in srcs:
            cmd = [
                aidl_bin,
                "--lang=ndk",
                f"--min_sdk_version={min_sdk}",
                *(f"-I{inc}" for inc in includes),
                "-h",
                out_inc,
                "-o",
                td_cpp,
                src,
            ]
            subprocess.run(cmd, check=True)

        cpp_files: list[tuple[str, str]] = []
        for root, _, files in os.walk(td_cpp):
            for fn in files:
                if fn.endswith(".cpp"):
                    full = os.path.join(root, fn)
                    rel = os.path.relpath(full, td_cpp).replace(os.sep, "/")
                    cpp_files.append((rel, full))
        cpp_files.sort()

        with open(out_cc, "wb") as out_f:
            for idx, (_, full) in enumerate(cpp_files):
                if idx > 0:
                    out_f.write(b"\n")
                with open(full, "rb") as in_f:
                    out_f.write(in_f.read())


def main() -> None:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="mode", required=True)

    p_srcjar = sub.add_parser("srcjar")
    p_srcjar.add_argument("--aidl", required=True)
    p_srcjar.add_argument("--framework-aidl", required=True)
    p_srcjar.add_argument("--out-jar", required=True)
    p_srcjar.add_argument("--include", action="append", default=[])
    p_srcjar.add_argument("srcs", nargs="+")

    p_ndk = sub.add_parser("ndk")
    p_ndk.add_argument("--aidl", required=True)
    p_ndk.add_argument("--min-sdk", required=True)
    p_ndk.add_argument("--out-include", required=True)
    p_ndk.add_argument("--out-cc", required=True)
    p_ndk.add_argument("--include", action="append", default=[])
    p_ndk.add_argument("--ndk-hdr", action="append", default=[])
    p_ndk.add_argument("srcs", nargs="+")

    args = parser.parse_args()
    if args.mode == "srcjar":
        _gen_srcjar(args.aidl, args.framework_aidl, args.include, args.srcs, args.out_jar)
    else:
        _gen_ndk(
            args.aidl,
            args.min_sdk,
            args.include,
            args.ndk_hdr,
            args.srcs,
            args.out_include,
            args.out_cc,
        )


if __name__ == "__main__":
    main()
