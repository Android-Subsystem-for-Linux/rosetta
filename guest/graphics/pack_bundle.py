"""Stages the guest graphics runtime bundle, generates 12 forwarding DSOs, runs ELF audits,
writes SHA256SUMS, merges static display/graphics assets, and emits mnt/manifests/graphics.json."""

import hashlib
import json
import os
import re
import shutil
import stat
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


def make_alias_dso(clang_bin, lld_bin, strip_bin, sysroot, dst, target_dir, target_lib, rpath, soname):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    run([
        clang_bin,
        "--target=aarch64-unknown-linux-gnu",
        f"--sysroot={sysroot}",
        "-shared",
        "-nostdlib",
        "-fuse-ld=lld",
        f"--ld-path={lld_bin}",
        "-Wl,--no-as-needed",
        "-Wl,--disable-new-dtags",
        f"-Wl,-rpath,{rpath}",
        f"-Wl,-soname,{soname}",
        f"-L{target_dir}",
        f"-l:{target_lib}",
        "-o",
        dst,
    ])
    run([strip_bin, "--strip-unneeded", dst])
    os.chmod(dst, 0o755)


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


def is_executable_resource(full_path, rel_path):
    mode = os.stat(full_path).st_mode
    if bool(mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)):
        return True
    return ".so" in rel_path and (rel_path.startswith("lib/") or "/lib/" in rel_path)


def executable_tree(names):
    grouped = {}
    for entry in sorted(set(names)):
        head, sep, tail = entry.partition("/")
        grouped.setdefault(head, []).append((sep, tail))
    tree = {}
    for head in sorted(grouped):
        items = grouped[head]
        if items[0][0] == "":
            tree[head] = True
        else:
            tree[head] = executable_tree([tail for _, tail in items])
    return tree


def main():
    spec_path, out_dir = sys.argv[1:3]
    with open(spec_path, "r", encoding="utf-8") as f:
        spec = json.load(f)

    clang_bin = spec["clang"]
    lld_bin = spec["lld"]
    strip_bin = spec["strip"]
    readelf_bin = spec["readelf"]
    nm_bin = spec["nm"]
    sysroot = spec["sysroot_dir"]

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    bundle_dir = os.path.join(out_dir, "mnt", "files", "graphics")
    lib_dir = os.path.join(bundle_dir, "lib")
    winsys_dir = os.path.join(lib_dir, "winsys")
    share_dir = os.path.join(bundle_dir, "share", "winsys")
    licenses_dir = os.path.join(bundle_dir, "licenses")
    for d in (lib_dir, winsys_dir, share_dir, licenses_dir):
        os.makedirs(d, exist_ok=True)

    # 1. Core guest libraries
    copy_and_strip(strip_bin, spec["mobileglues"], os.path.join(lib_dir, "libmobileglues.so"))
    copy_and_strip(strip_bin, spec["wlroots_rosetta"], os.path.join(lib_dir, "libwlroots-rosetta.so"))

    cxx_rts = ["libc++.so.1", "libc++abi.so.1", "libunwind.so.1"]
    for rt in cxx_rts:
        src = os.path.join(sysroot, "usr", "lib", "llvm-18", "lib", f"{rt}.0")
        copy_and_strip(strip_bin, src, os.path.join(lib_dir, rt))

    private_libs = spec["private_libs"]
    for name, src in sorted(private_libs.items()):
        copy_and_strip(strip_bin, src, os.path.join(winsys_dir, name))

    # 2. 12 tiny forwarding DSOs + unversioned libEGL.so linker script
    mg_aliases = ["libGL.so", "libGL.so.1", "libOpenGL.so", "libOpenGL.so.0", "libEGL.so.1"]
    for alias in mg_aliases:
        make_alias_dso(
            clang_bin, lld_bin, strip_bin, sysroot,
            os.path.join(lib_dir, alias), lib_dir, "libmobileglues.so", "$ORIGIN/winsys:$ORIGIN", alias,
        )
    with open(os.path.join(lib_dir, "libEGL.so"), "w", encoding="utf-8") as f:
        f.write("INPUT ( libEGL.so.1 )\n")

    gles2_aliases = ["libGLESv2.so", "libGLESv2.so.2"]
    for alias in gles2_aliases:
        make_alias_dso(
            clang_bin, lld_bin, strip_bin, sysroot,
            os.path.join(lib_dir, alias), winsys_dir, "libGLESv2_emulation.so", "$ORIGIN/winsys", alias,
        )

    winsys_egl_aliases = ["libEGL.so", "libEGL.so.1", "libEGL.so.19"]
    for alias in winsys_egl_aliases:
        make_alias_dso(
            clang_bin, lld_bin, strip_bin, sysroot,
            os.path.join(winsys_dir, alias), winsys_dir, "libwinsys-platform.so", "$ORIGIN", alias,
        )

    winsys_gles3_aliases = ["libGLESv3_CM.so", "libGLESv3_CM.so.19"]
    for alias in winsys_gles3_aliases:
        make_alias_dso(
            clang_bin, lld_bin, strip_bin, sysroot,
            os.path.join(winsys_dir, alias), winsys_dir, "libGLESv2_emulation.so", "$ORIGIN", alias,
        )

    # 3. Complete ELF audits
    verify_elf_common(readelf_bin, os.path.join(lib_dir, "libmobileglues.so"), r"\$ORIGIN/winsys:\$ORIGIN")
    verify_elf_common(readelf_bin, os.path.join(lib_dir, "libwlroots-rosetta.so"), "")
    for rt in cxx_rts:
        verify_elf_common(readelf_bin, os.path.join(lib_dir, rt), "")
    for name in sorted(private_libs):
        verify_elf_common(readelf_bin, os.path.join(winsys_dir, name), r".*\$ORIGIN:\$ORIGIN/\.\..*")
    for alias in mg_aliases:
        verify_elf_common(readelf_bin, os.path.join(lib_dir, alias), r"\$ORIGIN/winsys:\$ORIGIN")
    for alias in gles2_aliases:
        verify_elf_common(readelf_bin, os.path.join(lib_dir, alias), r"\$ORIGIN/winsys")
    for alias in winsys_egl_aliases + winsys_gles3_aliases:
        verify_elf_common(readelf_bin, os.path.join(winsys_dir, alias), r"\$ORIGIN")

    wlr_so = os.path.join(lib_dir, "libwlroots-rosetta.so")
    wlr_dyn = run([readelf_bin, "-d", wlr_so])
    for forbidden in ("libEGL", "libGLESv2", "libprotobuf-c", r"libc\+\+"):
        if re.search(rf"\(NEEDED\)[^\n]*{forbidden}", wlr_dyn):
            raise RuntimeError(f"libwlroots-rosetta.so must not depend on {forbidden}:\n{wlr_dyn}")

    wlr_syms = sorted(
        line.strip()
        for line in run([nm_bin, "--defined-only", "--dynamic", "--format=just-symbols", wlr_so]).splitlines()
        if line.strip()
    )
    if wlr_syms != EXPECTED_WLR_SYMS:
        raise RuntimeError(
            f"libwlroots-rosetta.so exported symbols mismatch.\nExpected: {EXPECTED_WLR_SYMS}\nActual:   {wlr_syms}"
        )

    # 4. Config, Wayland XML, licenses, and SHA256SUMS over the generated graphics bundle
    shutil.copyfile(spec["config_json"], os.path.join(share_dir, "config.json"))
    shutil.copyfile(spec["wayland_xml"], os.path.join(share_dir, "rosetta-gfxstream-unstable-v1.xml"))
    for dst_name, src_path in sorted(spec["licenses"].items()):
        shutil.copyfile(src_path, os.path.join(licenses_dir, dst_name))

    bundle_rel_files = []
    for root, _, files in os.walk(bundle_dir):
        for fname in files:
            full = os.path.join(root, fname)
            rel = os.path.relpath(full, bundle_dir).replace(os.sep, "/")
            bundle_rel_files.append((rel, full))
    bundle_rel_files.sort()
    with open(os.path.join(bundle_dir, "SHA256SUMS"), "w", encoding="utf-8") as f:
        for rel, full in bundle_rel_files:
            f.write(f"{sha256_file(full)}  {rel}\n")

    # 5. Merge static display/graphics assets (preserving execute bits)
    for rel, src in sorted(spec["static_assets"].items()):
        dst = os.path.join(out_dir, rel)
        if os.path.exists(dst):
            raise RuntimeError(f"duplicate asset path when merging static assets: {rel}")
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copy2(src, dst)

    # 6. Emit mnt/manifests/graphics.json matching ModuleRuntimeAssets.kt
    mnt_files_root = os.path.join(out_dir, "mnt", "files")
    exec_files = []
    for root, _, files in os.walk(mnt_files_root):
        for fname in files:
            full = os.path.join(root, fname)
            rel = os.path.relpath(full, mnt_files_root).replace(os.sep, "/")
            if is_executable_resource(full, rel):
                exec_files.append(rel)

    manifest_path = os.path.join(out_dir, "mnt", "manifests", "graphics.json")
    os.makedirs(os.path.dirname(manifest_path), exist_ok=True)
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump(executable_tree(exec_files), f, indent=4, sort_keys=True)
        f.write("\n")


if __name__ == "__main__":
    main()
