"""Hermetic Box64 codegen runner (wrappers table generation & dynacache_hashes.h)."""

import os
import shutil
import subprocess
import sys
import tempfile


def _run_wrappers(args: list[str]) -> None:
    python_bin, rebuild_script, out_wrapper_c, out_gen_dir, out_marker = args[:5]
    wrapper_headers = args[5:]

    os.makedirs(out_gen_dir, exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(out_wrapper_c)), exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="box64_codegen_") as tmpdir:
        gen_sub = os.path.join(tmpdir, "src", "wrapped", "generated")
        os.makedirs(gen_sub, exist_ok=True)
        os.makedirs(os.path.join(tmpdir, "src", "emu"), exist_ok=True)

        cmd = [
            python_bin,
            rebuild_script,
            tmpdir,
            "PANDORA",
            "HAVE_LD80BITS",
            "NOALIGN",
            "HAVE_TRACE",
            "ANDROID",
            "TERMUX",
            "STATICBUILD",
            "LA64",
            "PPC64LE",
            "--",
        ] + [os.path.abspath(h) for h in wrapper_headers]

        res = subprocess.run(cmd, check=False, capture_output=True, text=True)
        if res.returncode != 0:
            sys.stderr.write(res.stdout)
            sys.stderr.write(res.stderr)
            raise SystemExit(res.returncode)

        shutil.copy2(os.path.join(gen_sub, "wrapper.c"), out_wrapper_c)
        for entry in sorted(os.listdir(gen_sub)):
            if entry.endswith(".h") or entry == "functions_list.txt":
                shutil.copy2(os.path.join(gen_sub, entry), os.path.join(out_gen_dir, entry))

    with open(out_marker, "w", encoding="utf-8") as f:
        f.write("ok\n")


def _run_dynacache(args: list[str]) -> None:
    python_bin, dynacache_script, box64_marker, out_dynacache_h = args[:4]
    box64_root = os.path.dirname(os.path.abspath(box64_marker))
    os.makedirs(os.path.dirname(os.path.abspath(out_dynacache_h)), exist_ok=True)

    res = subprocess.run(
        [
            python_bin,
            dynacache_script,
            "--root",
            box64_root,
            "--output",
            os.path.abspath(out_dynacache_h),
        ],
        capture_output=True,
        check=False,
        text=True,
    )
    if res.returncode != 0:
        sys.stderr.write(res.stdout)
        sys.stderr.write(res.stderr)
        raise SystemExit(res.returncode)


def main() -> None:
    mode = sys.argv[1]
    if mode == "wrappers":
        _run_wrappers(sys.argv[2:])
    elif mode == "dynacache":
        _run_dynacache(sys.argv[2:])
    else:
        raise ValueError(f"unknown box64_codegen mode: {mode!r}")


if __name__ == "__main__":
    main()
