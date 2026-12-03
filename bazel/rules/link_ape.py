"""Fuses x86_64 and aarch64 Cosmopolitan ELF binaries into a single Fat APE."""

import os
import stat
import subprocess
import sys


def ape_cmd(binary, *extra):
    if sys.platform == "win32":
        return [binary, *extra]
    return ["/bin/sh", binary, *extra]


def main():
    apelink, pecheck, loader_x64, loader_a64, loader_m1, x64_elf, a64_elf, out = sys.argv[1:9]
    env = dict(os.environ)
    env["SOURCE_DATE_EPOCH"] = "0"

    if os.path.exists(out):
        os.unlink(out)

    subprocess.run(
        ape_cmd(
            apelink,
            "-l",
            loader_x64,
            "-l",
            loader_a64,
            "-M",
            loader_m1,
            "-o",
            out,
            x64_elf,
            a64_elf,
        ),
        env=env,
        check=True,
    )
    subprocess.run(ape_cmd(pecheck, out), env=env, check=True)
    if not os.path.isfile(out) or os.path.getsize(out) == 0:
        raise RuntimeError(f"apelink produced invalid Fat APE: {out}")
    st = os.stat(out)
    os.chmod(out, st.st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


if __name__ == "__main__":
    main()
