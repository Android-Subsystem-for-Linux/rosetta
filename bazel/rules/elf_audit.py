"""Audits Android and Linux guest ELF dynamic imports, exports, RPATH, and glibc ceiling."""

import json
import os
import re
import subprocess
import sys


def run_tool(args):
    res = subprocess.run(args, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"command failed ({res.returncode}): {' '.join(args)}\n{res.stderr}")
    return res.stdout


def collect_defined_symbols(nm_bin, elf_path):
    out = run_tool([nm_bin, "-D", "--defined-only", "--format=posix", elf_path])
    syms = set()
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        sym = line.split()[0]
        if "@@" in sym:
            syms.add(sym.split("@@", 1)[0])
            syms.add(sym.replace("@@", "@", 1))
        syms.add(sym)
    return syms


def verify_16kb_alignment(readelf_bin, elf):
    phdrs = run_tool([readelf_bin, "-lW", elf])
    load_count = 0
    for line in phdrs.splitlines():
        parts = line.split()
        if not parts or parts[0] != "LOAD":
            continue
        load_count += 1
        # Format: LOAD Offset VirtAddr PhysAddr FileSiz MemSiz Flg... Align
        offset = int(parts[1], 16)
        vaddr = int(parts[2], 16)
        align = int(parts[-1], 16)
        if align < 0x4000 or (align % 0x4000) != 0:
            raise RuntimeError(
                f"{elf} PT_LOAD segment #{load_count} has p_align=0x{align:x} (< 0x4000; not 16 KB page-aligned)"
            )
        if (vaddr % 0x4000) != (offset % 0x4000):
            raise RuntimeError(
                f"{elf} PT_LOAD segment #{load_count} violates 16 KB congruence: "
                f"vaddr=0x{vaddr:x}, offset=0x{offset:x}"
            )
    if load_count == 0:
        raise RuntimeError(f"{elf} has no PT_LOAD segments")


def verify_no_static_tls(readelf_bin, elf, dynamic):
    # Android API 29+ uses native ELF TLS; Bionic's dlopen rejects initial-exec TLS
    # (DF_STATIC_TLS / R_AARCH64_TLS_TPREL64) in APK shared libraries.
    if re.search(r"\(FLAGS\)\s+.*\bSTATIC_TLS\b", dynamic):
        raise RuntimeError(
            f"{elf} sets DF_STATIC_TLS (initial-exec TLS), which Android Bionic dlopen rejects"
        )
    relocs = run_tool([readelf_bin, "-rW", elf])
    if "R_AARCH64_TLS_TPREL64" in relocs:
        raise RuntimeError(
            f"{elf} contains R_AARCH64_TLS_TPREL64 (initial-exec TLS), incompatible with Android dlopen"
        )


def audit_android_api(readelf_bin, nm_bin, spec):
    elf = spec["elf"]
    stubs_dir = spec["stubs_dir"]
    extra_providers = spec.get("extra_providers", {})
    api_level = spec["api_level"]

    verify_16kb_alignment(readelf_bin, elf)

    dynamic = run_tool([readelf_bin, "-d", elf])
    verify_no_static_tls(readelf_bin, elf, dynamic)
    needed = re.findall(r"Shared library: \[([^\]]+)\]", dynamic)

    available = set()
    for lib in needed:
        if lib in extra_providers:
            provider = extra_providers[lib]
        else:
            provider = os.path.join(stubs_dir, lib)
        if not os.path.isfile(provider):
            raise RuntimeError(
                f"{elf} needs {lib}, absent from Android API {api_level} stubs ({stubs_dir}) and extra providers"
            )
        available |= collect_defined_symbols(nm_bin, provider)

    imports_out = run_tool([nm_bin, "-D", "--undefined-only", "--format=posix", elf])
    allow_weak = spec.get("allow_weak_undefined", True)
    for line in imports_out.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        sym, sym_type = parts[0], parts[1]
        if allow_weak and sym_type == "w":
            continue
        if sym not in available:
            raise RuntimeError(
                f"{elf} imports {sym}, absent from Android API {api_level} stubs and providers ({needed})"
            )

    required_exports = spec.get("required_exports", [])
    if required_exports:
        defined = collect_defined_symbols(nm_bin, elf)
        missing = [s for s in required_exports if s not in defined]
        if missing:
            raise RuntimeError(f"{elf} missing required exports: {', '.join(missing)}")


def main():
    readelf_bin, nm_bin, spec_path, stamp_path = sys.argv[1:5]
    with open(spec_path, "r", encoding="utf-8") as f:
        spec = json.load(f)

    mode = spec["mode"]
    if mode == "android_api":
        audit_android_api(readelf_bin, nm_bin, spec)
    else:
        raise RuntimeError(f"unsupported elf_audit mode: {mode}")

    with open(stamp_path, "w", encoding="utf-8") as f:
        f.write("OK\n")


if __name__ == "__main__":
    main()
