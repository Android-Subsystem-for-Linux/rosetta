"""Hermetic Box64 codegen runner (wrapper.c, wrapper.h, wrapped* headers, dynacache_hashes.h, git_head.h)."""

import os
import shutil
import subprocess
import sys
import tempfile


def main() -> None:
    (
        python_bin,
        rebuild_script,
        dynacache_script,
        box64_marker,
        out_wrapper_c,
        out_dynacache_h,
        out_git_head_h,
        out_gen_dir,
        out_marker,
    ) = sys.argv[1:10]
    wrapper_headers = sys.argv[10:]

    box64_root = os.path.dirname(os.path.abspath(box64_marker))
    os.makedirs(out_gen_dir, exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(out_wrapper_c)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(out_dynacache_h)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(out_git_head_h)), exist_ok=True)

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

        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode != 0:
            sys.stderr.write(res.stdout)
            sys.stderr.write(res.stderr)
            raise SystemExit(res.returncode)

        shutil.copy2(os.path.join(gen_sub, "wrapper.c"), out_wrapper_c)
        for entry in sorted(os.listdir(gen_sub)):
            if entry.endswith(".h") or entry == "functions_list.txt":
                shutil.copy2(os.path.join(gen_sub, entry), os.path.join(out_gen_dir, entry))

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
        text=True,
    )
    if res.returncode != 0:
        sys.stderr.write(res.stdout)
        sys.stderr.write(res.stderr)
        raise SystemExit(res.returncode)

    with open(out_git_head_h, "w", encoding="utf-8") as f:
        f.write('#define GITREV "nogit"\n')

    with open(out_marker, "w", encoding="utf-8") as f:
        f.write("ok\n")


if __name__ == "__main__":
    main()
