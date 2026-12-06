"""Stages the guest graphics runtime bundle (`libasl-egl.so`, gfxstream guest libs,
`libmobileglues.so`, `libasl-vulkan.so`, runtime config & licenses), writes per-directory
hidden `.metadata` for decorfs execute bits and symlinks, runs ELF audits, writes
SHA256SUMS, and merges static graphics assets under mnt/opt/graphics/."""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys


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
    return dyn


def exported_symbols(readelf_bin, elf_path):
    out = run([readelf_bin, "--dyn-syms", "-W", elf_path])
    syms = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) < 8:
            continue
        bind, vis, ndx, name = parts[4], parts[5], parts[6], parts[7]
        if ndx != "UND" and bind in ("GLOBAL", "WEAK") and vis == "DEFAULT":
            syms.add(name.split("@")[0])
    return syms


def verify_symbol_isolation(readelf_bin, private_dir):
    mg_syms = exported_symbols(readelf_bin, os.path.join(private_dir, "libmobileglues.so"))
    leaked_egl = sorted(s for s in mg_syms if s.startswith("egl"))
    if leaked_egl:
        raise RuntimeError(f"libmobileglues.so must not export public EGL symbols: {leaked_egl[:10]}")
    if "mg_egl_dispatch" not in mg_syms:
        raise RuntimeError("libmobileglues.so missing required mg_egl_dispatch symbol")
    if "glActiveTextureARB" not in mg_syms:
        raise RuntimeError("libmobileglues.so missing required glActiveTextureARB symbol")

    egl_syms = exported_symbols(readelf_bin, os.path.join(private_dir, "libasl-egl.so"))
    leaked_gl = sorted(s for s in egl_syms if s.startswith("gl"))
    if leaked_gl:
        raise RuntimeError(f"libasl-egl.so must not export public GL symbols: {leaked_gl[:10]}")
    for req in ("eglCreateImageKHR", "eglQueryDmaBufFormatsEXT", "eglQueryDevicesEXT"):
        if req not in egl_syms:
            raise RuntimeError(f"libasl-egl.so missing required symbol {req}")

    gbm_syms = exported_symbols(readelf_bin, os.path.join(private_dir, "libasl-gbm.so"))
    for req in ("gbm_create_device", "gbm_bo_create_with_modifiers", "gbm_bo_get_fd"):
        if req not in gbm_syms:
            raise RuntimeError(f"libasl-gbm.so missing required symbol {req}")

    gles_syms = exported_symbols(readelf_bin, os.path.join(private_dir, "libasl-gles.so"))
    for req in ("glGetString", "glGetStringi", "glEGLImageTargetTexture2DOES", "glEGLImageTargetRenderbufferStorageOES"):
        if req not in gles_syms:
            raise RuntimeError(f"libasl-gles.so missing required symbol {req}")

    vk_syms = exported_symbols(readelf_bin, os.path.join(private_dir, "libasl-vulkan.so"))
    for req in (
        "vk_icdGetInstanceProcAddr",
        "vk_icdGetPhysicalDeviceProcAddr",
        "vk_icdNegotiateLoaderICDInterfaceVersion",
    ):
        if req not in vk_syms:
            raise RuntimeError(f"libasl-vulkan.so missing required ICD symbol {req}")
    unexpected_vk = sorted(
        s for s in vk_syms
        if not s.startswith("vk_icd") and s not in ("_edata", "__bss_start", "_end")
    )
    if unexpected_vk:
        raise RuntimeError(f"libasl-vulkan.so leaked non-ICD public symbols: {unexpected_vk[:10]}")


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

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    bundle_dir = os.path.join(out_dir, "mnt", "opt", "graphics")
    bin_dir = os.path.join(bundle_dir, "bin")
    lib_dir = os.path.join(bundle_dir, "lib")
    private_dir = os.path.join(lib_dir, "private")
    mg_share_dir = os.path.join(bundle_dir, "share", "mobileglues")
    icd_dir = os.path.join(bundle_dir, "share", "vulkan", "icd.d")
    licenses_dir = os.path.join(bundle_dir, "licenses")
    for d in (bin_dir, lib_dir, private_dir, mg_share_dir, icd_dir, licenses_dir):
        os.makedirs(d, exist_ok=True)

    # 1. Core guest GL/EGL/Vulkan libraries (all private runtimes isolated inside lib/private/)
    copy_and_strip(strip_bin, spec["mobileglues"], os.path.join(private_dir, "libmobileglues.so"))

    sysroot_rts = [
        ("libc++.so.1", os.path.join("usr", "lib", "llvm-18", "lib", "libc++.so.1.0")),
        ("libc++abi.so.1", os.path.join("usr", "lib", "llvm-18", "lib", "libc++abi.so.1.0")),
        ("libunwind.so.1", os.path.join("usr", "lib", "llvm-18", "lib", "libunwind.so.1.0")),
        (
            "libwayland-client.so.0",
            os.path.join("usr", "lib", "aarch64-linux-gnu", "libwayland-client.so.0.22.0"),
        ),
        (
            "libffi.so.8",
            os.path.join("usr", "lib", "aarch64-linux-gnu", "libffi.so.8.1.4"),
        ),
    ]
    for rt, rel_src in sysroot_rts:
        copy_and_strip(strip_bin, os.path.join(sysroot, rel_src), os.path.join(private_dir, rt))

    private_libs = spec["private_libs"]
    for name, src in sorted(private_libs.items()):
        copy_and_strip(strip_bin, src, os.path.join(private_dir, name))

    # 2. Complete ELF audits for GL/EGL/Vulkan libraries
    verify_elf_common(readelf_bin, os.path.join(private_dir, "libmobileglues.so"), r"\$ORIGIN:\$ORIGIN/\.\.")
    for rt, _ in sysroot_rts:
        verify_elf_common(readelf_bin, os.path.join(private_dir, rt), "")
    for name in sorted(private_libs):
        verify_elf_common(readelf_bin, os.path.join(private_dir, name), r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*")
    verify_symbol_isolation(readelf_bin, private_dir)

    # 3. Config, Vulkan ICD manifest, licenses, and SHA256SUMS over guest-visible graphics files
    shutil.copyfile(spec["config_json"], os.path.join(mg_share_dir, "config.json"))
    icd_manifest = {
        "file_format_version": "1.0.0",
        "ICD": {
            "library_path": "/mnt/asl/opt/graphics/lib/private/libasl-vulkan.so",
            "api_version": "1.4.0",
        },
    }
    icd_path = os.path.join(icd_dir, "asl_icd.aarch64.json")
    with open(icd_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(icd_manifest, f, indent=2)
        f.write("\n")
    os.chmod(icd_path, 0o644)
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
        symlinks={
            "libEGL.so": "private/libasl-egl.so",
            "libEGL.so.1": "private/libasl-egl.so",
            "libGL.so": "private/libmobileglues.so",
            "libGL.so.1": "private/libmobileglues.so",
            "libGLESv1_CM.so": "private/libGLESv1_CM_emulation.so",
            "libGLESv1_CM.so.1": "private/libGLESv1_CM_emulation.so",
            "libGLESv2.so": "private/libasl-gles.so",
            "libGLESv2.so.2": "private/libasl-gles.so",
            "libOpenGL.so": "private/libmobileglues.so",
            "libOpenGL.so.0": "private/libmobileglues.so",
            "libgbm.so": "private/libasl-gbm.so",
            "libgbm.so.1": "private/libasl-gbm.so",
        },
    )
    write_metadata(
        private_dir,
        executables=["libmobileglues.so"] + list(private_libs.keys()) + [rt for rt, _ in sysroot_rts],
        symlinks={
            "libEGL.so": "libasl-egl.so",
            "libEGL.so.1": "libasl-egl.so",
            "libEGL.so.19": "libasl-egl.so",
            "libGLESv3_CM.so": "libGLESv2_emulation.so",
        },
    )
    write_metadata(
        bin_dir,
        executables=["asl-desktop-session"],
    )


if __name__ == "__main__":
    main()
