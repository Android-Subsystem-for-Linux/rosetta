"""Stages the guest graphics runtime bundle, writes per-directory hidden `.metadata`
for decorfs execute bits and symlinks, runs ELF audits, writes SHA256SUMS, and merges
static display/graphics assets under mnt/."""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys


EXPECTED_WLR_SYMS = sorted([
    "wlr_allocator_autocreate",
    "wlr_backend_autocreate",
    "wlr_pointer_constraint_v1_send_activated",
    "wlr_pointer_constraint_v1_send_deactivated",
    "wlr_renderer_autocreate",
    "wlr_renderer_init_wl_display",
    "wlr_seat_create",
])


def run(cmd):
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"command failed ({res.returncode}): {' '.join(cmd)}\n{res.stdout}\n{res.stderr}")
    return res.stdout


def copy_and_strip(strip_bin, src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o755)
    run([strip_bin, "--strip-unneeded", dst])


def verify_elf_common(readelf_bin, elf_path, expected_rpath_pattern):
    hdr = run([readelf_bin, "-h", elf_path])
    if "ELF64" not in hdr or "AArch64" not in hdr:
        raise RuntimeError(f"{elf_path} is not an AArch64 ELF64 binary")

    dyn = run([readelf_bin, "-d", elf_path])
    if "(RUNPATH)" in dyn:
        raise RuntimeError(f"{elf_path} unexpectedly uses DT_RUNPATH instead of DT_RPATH:\n{dyn}")
    if expected_rpath_pattern:
        if not re.search(rf"\(RPATH\)[^\n]*\[{expected_rpath_pattern}\]", dyn):
            raise RuntimeError(
                f"{elf_path} missing expected DT_RPATH matching [{expected_rpath_pattern}]:\n{dyn}"
            )

    ver = run([readelf_bin, "--version-info", elf_path])
    for match in re.finditer(r"GLIBC_2\.([0-9]+)", ver):
        minor = int(match.group(1))
        if minor > 38:
            raise RuntimeError(
                f"{elf_path} requires unsupported glibc symbol version GLIBC_2.{minor} (> GLIBC_2.38)"
            )


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def write_metadata(dir_path, executables=None, symlinks=None):
    payload = {}
    if executables:
        payload["executables"] = sorted(executables)
    if symlinks:
        payload["symlinks"] = dict(sorted(symlinks.items()))
    if not payload:
        return
    meta_path = os.path.join(dir_path, ".metadata")
    with open(meta_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(payload, f, indent=2, sort_keys=True)
        f.write("\n")
    os.chmod(meta_path, 0o644)


def main():
    spec_path, out_dir = sys.argv[1:3]
    with open(spec_path, "r", encoding="utf-8") as f:
        spec = json.load(f)

    strip_bin = spec["strip"]
    readelf_bin = spec["readelf"]
    nm_bin = spec["nm"]
    sysroot = spec["sysroot_dir"]

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    bundle_dir = os.path.join(out_dir, "mnt", "graphics")
    lib_dir = os.path.join(bundle_dir, "lib")
    winsys_dir = os.path.join(lib_dir, "winsys")
    share_dir = os.path.join(bundle_dir, "share", "winsys")
    licenses_dir = os.path.join(bundle_dir, "licenses")
    for d in (lib_dir, winsys_dir, share_dir, licenses_dir):
        os.makedirs(d, exist_ok=True)

    # 1. Core guest libraries
    copy_and_strip(strip_bin, spec["mobileglues"], os.path.join(lib_dir, "libmobileglues.so"))
    copy_and_strip(strip_bin, spec["wlroots_asl"], os.path.join(lib_dir, "libwlroots-asl.so"))

    cxx_rts = ["libc++.so.1", "libc++abi.so.1", "libunwind.so.1"]
    for rt in cxx_rts:
        src = os.path.join(sysroot, "usr", "lib", "llvm-18", "lib", f"{rt}.0")
        copy_and_strip(strip_bin, src, os.path.join(lib_dir, rt))

    private_libs = spec["private_libs"]
    for name, src in sorted(private_libs.items()):
        copy_and_strip(strip_bin, src, os.path.join(winsys_dir, name))

    # 2. Complete ELF audits
    verify_elf_common(readelf_bin, os.path.join(lib_dir, "libmobileglues.so"), r"\$ORIGIN/winsys:\$ORIGIN")
    verify_elf_common(readelf_bin, os.path.join(lib_dir, "libwlroots-asl.so"), "")
    for rt in cxx_rts:
        verify_elf_common(readelf_bin, os.path.join(lib_dir, rt), "")
    for name in sorted(private_libs):
        verify_elf_common(readelf_bin, os.path.join(winsys_dir, name), r".*\$ORIGIN:\$ORIGIN/\.\..*")

    wlr_so = os.path.join(lib_dir, "libwlroots-asl.so")
    wlr_dyn = run([readelf_bin, "-d", wlr_so])
    for forbidden in ("libEGL", "libGLESv2", "libprotobuf-c", r"libc\+\+"):
        if re.search(rf"\(NEEDED\)[^\n]*{forbidden}", wlr_dyn):
            raise RuntimeError(f"libwlroots-asl.so must not depend on {forbidden}:\n{wlr_dyn}")

    wlr_syms = sorted(
        line.strip()
        for line in run([nm_bin, "--defined-only", "--dynamic", "--format=just-symbols", wlr_so]).splitlines()
        if line.strip()
    )
    if wlr_syms != EXPECTED_WLR_SYMS:
        raise RuntimeError(
            f"libwlroots-asl.so exported symbols mismatch.\nExpected: {EXPECTED_WLR_SYMS}\nActual:   {wlr_syms}"
        )

    # 3. Config, Wayland XML, licenses, and SHA256SUMS over guest-visible graphics files
    shutil.copyfile(spec["config_json"], os.path.join(share_dir, "config.json"))
    shutil.copyfile(spec["wayland_xml"], os.path.join(share_dir, "asl-gfxstream-unstable-v1.xml"))
    for dst_name, src_path in sorted(spec["licenses"].items()):
        shutil.copyfile(src_path, os.path.join(licenses_dir, dst_name))

    bundle_rel_files = []
    for root, _, files in os.walk(bundle_dir):
        for fname in files:
            if fname == ".metadata":
                continue
            full = os.path.join(root, fname)
            rel = os.path.relpath(full, bundle_dir).replace(os.sep, "/")
            bundle_rel_files.append((rel, full))
    bundle_rel_files.sort()
    with open(os.path.join(bundle_dir, "SHA256SUMS"), "w", encoding="utf-8") as f:
        for rel, full in bundle_rel_files:
            f.write(f"{sha256_file(full)}  {rel}\n")

    # 4. Merge static display/graphics assets
    for rel, src in sorted(spec["static_assets"].items()):
        dst = os.path.join(out_dir, rel)
        if os.path.exists(dst):
            raise RuntimeError(f"duplicate asset path when merging static assets: {rel}")
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)

    # 5. Hidden decorfs `.metadata` files (explicit execute bits + real symlinks; excluded from SHA256SUMS)
    write_metadata(
        lib_dir,
        executables=["libmobileglues.so", "libwlroots-asl.so"] + cxx_rts,
        symlinks={
            "libEGL.so": "libmobileglues.so",
            "libEGL.so.1": "libmobileglues.so",
            "libGL.so": "libmobileglues.so",
            "libGL.so.1": "libmobileglues.so",
            "libGLESv2.so": "winsys/libGLESv2_emulation.so",
            "libGLESv2.so.2": "winsys/libGLESv2_emulation.so",
            "libOpenGL.so": "libmobileglues.so",
            "libOpenGL.so.0": "libmobileglues.so",
        },
    )
    write_metadata(
        winsys_dir,
        executables=list(private_libs.keys()),
        symlinks={
            "libEGL.so": "libwinsys-platform.so",
            "libEGL.so.1": "libwinsys-platform.so",
            "libEGL.so.19": "libwinsys-platform.so",
            "libGLESv3_CM.so": "libGLESv2_emulation.so",
        },
    )
    write_metadata(
        os.path.join(bundle_dir, "bin"),
        executables=["asl-desktop-session"],
    )
    write_metadata(
        os.path.join(bundle_dir, "share", "labwc"),
        executables=["autostart"],
    )


if __name__ == "__main__":
    main()
