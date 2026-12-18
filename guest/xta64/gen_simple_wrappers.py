"""Preprocesses Box64's generated wrapper.c with -DARM64 and emits simple_wrappers.rs."""

import os
import subprocess
import sys


def main() -> None:
    clang_bin, sysroot_marker, box64_src_marker, box64_gen_marker, wrapper_c, out_rs = sys.argv[1:7]
    sysroot = os.path.dirname(os.path.abspath(sysroot_marker))
    box64_src = os.path.dirname(os.path.abspath(box64_src_marker))
    box64_gen = os.path.dirname(os.path.abspath(box64_gen_marker))

    cmd = [
        clang_bin,
        "--target=aarch64-unknown-linux-gnu",
        f"--sysroot={sysroot}",
        "-std=gnu11",
        "-DARM64",
        "-DNOGIT",
        "-DCONFIG_64BIT",
        "-isystem",
        os.path.join(sysroot, "usr", "include", "aarch64-linux-gnu"),
        "-isystem",
        os.path.join(sysroot, "usr", "include"),
        "-I",
        os.path.join(box64_src, "src", "include"),
        "-I",
        os.path.join(box64_src, "src"),
        "-I",
        os.path.join(box64_src, "src", "emu"),
        "-I",
        os.path.join(box64_gen, "src"),
        "-I",
        os.path.join(box64_gen, "src", "wrapped", "generated"),
        "-E",
        "-P",
        wrapper_c,
    ]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        sys.stderr.write(res.stderr)
        raise SystemExit(res.returncode)

    text = res.stdout
    marker = "int isSimpleWrapper(wrapper_t fun) {"
    start = text.find(marker)
    if start < 0:
        raise RuntimeError("wrapper.c preprocessed output missing isSimpleWrapper")
    body = text[start:]
    end = body.find("\n}")
    if end < 0:
        raise RuntimeError("isSimpleWrapper body missing closing brace")
    body = body[:end]

    names = []
    for raw_line in body.splitlines():
        line = raw_line.strip()
        if not line.startswith("if (fun == &"):
            continue
        rest = line[len("if (fun == &") :]
        if ") return " not in rest:
            raise RuntimeError(f"cannot parse isSimpleWrapper branch: {line}")
        name, val_str = rest.split(") return ", 1)
        if not val_str.endswith(";"):
            raise RuntimeError(f"cannot parse isSimpleWrapper return value: {line}")
        if int(val_str[:-1]) != 0:
            names.append(name)

    if not names:
        raise RuntimeError("isSimpleWrapper yielded zero simple wrappers")

    lines = [
        "/* Generated from Box64 wrapper.c with -DARM64. Do not edit. */",
        "#[allow(non_snake_case, clippy::all)]",
        'unsafe extern "C" {',
    ]
    for name in names:
        lines.append(f"    fn {name}(emu: *mut x64emu_t, fnc: usize);")
    lines.append("}")
    lines.append("")
    lines.append("#[allow(clippy::all)]")
    lines.append(f"pub static SIMPLE_WRAPPERS: [wrapper_t; {len(names)}] = [")
    for name in names:
        lines.append(f"    Some({name}),")
    lines.append("];")
    lines.append("")

    os.makedirs(os.path.dirname(os.path.abspath(out_rs)), exist_ok=True)
    with open(out_rs, "w", encoding="utf-8") as f:
        f.write("\n".join(lines))


if __name__ == "__main__":
    main()
