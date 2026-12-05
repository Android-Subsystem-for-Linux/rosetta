"""Stages the guest graphics runtime bundle and self-contained asl-compositor, writes
per-directory hidden `.metadata` for decorfs execute bits and symlinks, runs ELF audits
including full transitive DT_NEEDED closure verification, writes SHA256SUMS, and merges
static display/graphics assets under mnt/."""

from collections import deque
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys


EXPECTED_INTERP = "/mnt/asl/sysroot/lib/ld-linux-aarch64.so.1"

# Exact shared libraries provided by `/mnt/asl/sysroot/lib/` (`@guest_glibc_sysroot`).
SYSROOT_BASE_LIBS = frozenset({
    "ld-linux-aarch64.so.1",
    "libc.so.6",
    "libdl.so.2",
    "libgcc_s.so.1",
    "libm.so.6",
    "libmvec.so.1",
    "libpthread.so.0",
    "libresolv.so.2",
    "librt.so.1",
    "libutil.so.1",
})

FORBIDDEN_COMPOSITOR_NEEDED = (
    "libEGL",
    "libGLESv2",
    "libGL.so",
    "libprotobuf-c",
    r"libc\+\+",
    "libwlroots",
    "libwayland-",
    "libinput",
    "libudev",
    "libicu",
    "libxml2",
)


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


def read_dt_needed(readelf_bin, elf_path):
    dyn = run([readelf_bin, "-d", elf_path])
    return re.findall(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]", dyn)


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
    return dyn


def verify_interp(readelf_bin, elf_path, expected_interp):
    phdrs = run([readelf_bin, "-l", elf_path])
    match = re.search(r"Requesting program interpreter:\s+([^\]]+)\]", phdrs)
    if not match or match.group(1).strip() != expected_interp:
        raise RuntimeError(
            f"{elf_path} PT_INTERP mismatch (expected {expected_interp}):\n{phdrs}"
        )


def stage_compositor_closure(strip_bin, readelf_bin, compositor_bin, comp_sysroot, comp_lib_dir):
    """Copies and audits the exact transitive DT_NEEDED runtime closure for asl-compositor."""
    lib_search_dir = os.path.join(comp_sysroot, "usr", "lib", "aarch64-linux-gnu")
    visited = set()
    staged = []
    queue = deque(read_dt_needed(readelf_bin, compositor_bin))

    while queue:
        soname = queue.popleft()
        if soname in visited or soname in SYSROOT_BASE_LIBS:
            continue
        visited.add(soname)

        candidate = os.path.join(lib_search_dir, soname)
        if not os.path.exists(candidate):
            raise RuntimeError(
                f"asl-compositor transitive DT_NEEDED {soname} not found in {lib_search_dir}"
            )
        real_src = os.path.realpath(candidate)
        dst = os.path.join(comp_lib_dir, soname)
        copy_and_strip(strip_bin, real_src, dst)
        verify_elf_common(readelf_bin, dst, "")
        staged.append(soname)
        for dep in read_dt_needed(readelf_bin, dst):
            if dep not in visited and dep not in SYSROOT_BASE_LIBS:
                queue.append(dep)

    staged.sort()
    return staged


def write_compositor_licenses(comp_sysroot, dst_path):
    doc_dir = os.path.join(comp_sysroot, "usr", "share", "doc")
    parts = []
    if os.path.isdir(doc_dir):
        for pkg in sorted(os.listdir(doc_dir)):
            if pkg.endswith("-dev"):
                continue
            cpath = os.path.join(doc_dir, pkg, "copyright")
            if os.path.isfile(cpath):
                with open(cpath, "r", encoding="utf-8", errors="replace") as f:
                    parts.append(f"===== {pkg} =====\n{f.read().strip()}\n")
    with open(dst_path, "w", encoding="utf-8", newline="\n") as out:
        out.write("\n".join(parts))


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
    sysroot = spec["sysroot_dir"]
    comp_sysroot = spec["compositor_sysroot_dir"]

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    bundle_dir = os.path.join(out_dir, "mnt", "graphics")
    bin_dir = os.path.join(bundle_dir, "bin")
    lib_dir = os.path.join(bundle_dir, "lib")
    winsys_dir = os.path.join(lib_dir, "winsys")
    comp_lib_dir = os.path.join(lib_dir, "compositor")
    share_dir = os.path.join(bundle_dir, "share", "winsys")
    licenses_dir = os.path.join(bundle_dir, "licenses")
    for d in (bin_dir, lib_dir, winsys_dir, comp_lib_dir, share_dir, licenses_dir):
        os.makedirs(d, exist_ok=True)

    # 1. Core guest GL/EGL libraries (private C++ runtime isolated inside lib/winsys/)
    copy_and_strip(strip_bin, spec["mobileglues"], os.path.join(lib_dir, "libmobileglues.so"))

    cxx_rts = ["libc++.so.1", "libc++abi.so.1", "libunwind.so.1"]
    for rt in cxx_rts:
        src = os.path.join(sysroot, "usr", "lib", "llvm-18", "lib", f"{rt}.0")
        copy_and_strip(strip_bin, src, os.path.join(winsys_dir, rt))

    private_libs = spec["private_libs"]
    for name, src in sorted(private_libs.items()):
        copy_and_strip(strip_bin, src, os.path.join(winsys_dir, name))

    # 2. Self-contained Wayland compositor and exact transitive runtime `.so` closure
    compositor_dst = os.path.join(bin_dir, "asl-compositor")
    copy_and_strip(strip_bin, spec["asl_compositor"], compositor_dst)
    comp_dyn = verify_elf_common(
        readelf_bin,
        compositor_dst,
        r"\$ORIGIN/\.\./lib/compositor:/mnt/asl/sysroot/lib",
    )
    verify_interp(readelf_bin, compositor_dst, EXPECTED_INTERP)
    for forbidden in FORBIDDEN_COMPOSITOR_NEEDED:
        if re.search(rf"\(NEEDED\)[^\n]*{forbidden}", comp_dyn):
            raise RuntimeError(
                f"asl-compositor must not depend on {forbidden}:\n{comp_dyn}"
            )
    staged_comp_libs = stage_compositor_closure(
        strip_bin, readelf_bin, compositor_dst, comp_sysroot, comp_lib_dir
    )

    # 3. Complete ELF audits for GL/EGL libraries
    verify_elf_common(readelf_bin, os.path.join(lib_dir, "libmobileglues.so"), r"\$ORIGIN/winsys:\$ORIGIN")
    for rt in cxx_rts:
        verify_elf_common(readelf_bin, os.path.join(winsys_dir, rt), "")
    for name in sorted(private_libs):
        verify_elf_common(readelf_bin, os.path.join(winsys_dir, name), r".*\$ORIGIN:\$ORIGIN/\.\..*")

    # 4. Config, licenses, and SHA256SUMS over guest-visible graphics files
    shutil.copyfile(spec["config_json"], os.path.join(share_dir, "config.json"))
    for dst_name, src_path in sorted(spec["licenses"].items()):
        shutil.copyfile(src_path, os.path.join(licenses_dir, dst_name))
    write_compositor_licenses(
        comp_sysroot, os.path.join(licenses_dir, "compositor-runtime-COPYRIGHT.txt")
    )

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

    # 5. Merge static display/graphics assets
    for rel, src in sorted(spec["static_assets"].items()):
        dst = os.path.join(out_dir, rel)
        if os.path.exists(dst):
            raise RuntimeError(f"duplicate asset path when merging static assets: {rel}")
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)

    # 6. Hidden decorfs `.metadata` files (explicit execute bits + real symlinks; excluded from SHA256SUMS)
    write_metadata(
        lib_dir,
        executables=["libmobileglues.so"],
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
        executables=list(private_libs.keys()) + cxx_rts,
        symlinks={
            "libEGL.so": "libasl-egl.so",
            "libEGL.so.1": "libasl-egl.so",
            "libEGL.so.19": "libasl-egl.so",
            "libGLESv3_CM.so": "libGLESv2_emulation.so",
        },
    )
    write_metadata(
        comp_lib_dir,
        executables=staged_comp_libs,
    )
    write_metadata(
        bin_dir,
        executables=["asl-compositor", "asl-desktop-session"],
    )
    write_metadata(
        os.path.join(bundle_dir, "share", "labwc"),
        executables=["autostart"],
    )


if __name__ == "__main__":
    main()
