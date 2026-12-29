"""Per-ELF strip/audit actions, parallel sysroot staging, and bundle assembly for guest graphics.

Subcommands:
- `strip-audit <spec.json>`: strips and audits one built ELF binary or shared library.
- `sysroot-one <spec.json>`: strips and audits one immutable Debian sysroot runtime library.
- `pack <spec.json>`: assembles stripped ELFs, config, Vulkan ICD manifest, licenses,
  SHA256SUMS, and the EROFS execute-bit/symlink manifest.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import sys
from typing import Any

from bazel.rules import elf_audit
from bazel.rules.stage_bundle import write_sha256sums

_PRIVATE_RPATH_PATTERN = r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*"
_BIN_RPATH_PATTERN = r"\$ORIGIN/\.\./lib/private:\$ORIGIN/\.\./lib/xta64"

_EXPECTED_PRIVATE_SONAMES = {
    "libasl.graphics.egl.so": "libasl.graphics.egl.so",
    "libasl.graphics.gbm.so": "libgbm.so.1",
    "libasl.graphics.vulkan.so": "libasl.graphics.vulkan.so",
}

_REQUIRED_EXPORTS: dict[str, tuple[str, ...]] = {
    "libmobileglues.so": (
        "mg_egl_dispatch",
        "glActiveTextureARB",
        "glEGLImageTargetTexture2DOES",
        "glEGLImageTargetRenderbufferStorageOES",
        "glXChooseFBConfig",
        "glXMakeCurrent",
    ),
    "libasl.graphics.egl.so": (
        "eglCreateImageKHR",
        "eglQueryDmaBufFormatsEXT",
        "eglQueryDevicesEXT",
    ),
    "libasl.graphics.gbm.so": (
        "gbm_create_device",
        "gbm_bo_create_with_modifiers",
        "gbm_bo_get_fd",
    ),
    "libGLESv2_emulation.so": (
        "glGetString",
        "glGetStringi",
        "glGetIntegerv",
        "glEGLImageTargetTexture2DOES",
        "glEGLImageTargetRenderbufferStorageOES",
        "glMapBufferOES",
        "glUnmapBufferOES",
        "glGetBufferPointerv",
        "glGetBufferPointervOES",
        "glBlendBarrier",
        "glCopyImageSubData",
        "glEnablei",
        "glDrawElementsBaseVertex",
        "glFramebufferTexture",
        "glPrimitiveBoundingBox",
        "glGetGraphicsResetStatus",
        "glMinSampleShading",
        "glPatchParameteri",
        "glTexBuffer",
        "glTexBufferRange",
        "glTexStorage3DMultisample",
        "glMultiDrawArraysEXT",
        "glMultiDrawElementsIndirectEXT",
        "glMultiDrawElementsBaseVertexEXT",
        "glCopyImageSubDataEXT",
        "glMinSampleShadingOES",
        "glClipControlEXT",
        "glBindFragDataLocationIndexedEXT",
        "glGenQueriesEXT",
        "glDeleteQueriesEXT",
        "glIsQueryEXT",
        "glBeginQueryEXT",
        "glEndQueryEXT",
        "glGetQueryivEXT",
        "glQueryCounterEXT",
        "glPolygonModeNV",
    ),
    "libGL_zink.so": ("glXCreateContext", "glXGetProcAddress", "glGetString"),
    "libEGL_zink.so": ("eglGetDisplay", "eglCreateContext", "eglSwapBuffers"),
}

_FORBIDDEN_EXPORT_PREFIXES = {
    "libmobileglues.so": ("egl", "must not export public EGL symbols"),
    "libasl.graphics.egl.so": ("gl", "must not export public GL symbols"),
}

_FORBIDDEN_PLT_PREFIXES = {
    "libEGL_emulation.so": "egl",
    "libGLESv2_emulation.so": "gl",
    "libGLESv1_CM_emulation.so": "gl",
}

_C11_THREAD_SYM = re.compile(r"^(mtx|cnd|thrd|tss)_|^call_once$")

_SYMLINKS = {
    "lib/libEGL.so": "private/libasl.graphics.egl.so",
    "lib/libEGL.so.1": "private/libasl.graphics.egl.so",
    "lib/libGL.so": "private/libmobileglues.so",
    "lib/libGL.so.1": "private/libmobileglues.so",
    "lib/libGLX.so": "private/libmobileglues.so",
    "lib/libGLX.so.0": "private/libmobileglues.so",
    "lib/libGLESv1_CM.so": "private/libGLESv1_CM_emulation.so",
    "lib/libGLESv1_CM.so.1": "private/libGLESv1_CM_emulation.so",
    "lib/libGLESv2.so": "private/libGLESv2_emulation.so",
    "lib/libGLESv2.so.2": "private/libGLESv2_emulation.so",
    "lib/libOpenGL.so": "private/libmobileglues.so",
    "lib/libOpenGL.so.0": "private/libmobileglues.so",
    "lib/libgbm.so": "private/libasl.graphics.gbm.so",
    "lib/libgbm.so.1": "private/libasl.graphics.gbm.so",
    "lib/private/libEGL.so": "libasl.graphics.egl.so",
    "lib/private/libEGL.so.1": "libasl.graphics.egl.so",
    # MobileGlues (gles/loader.cpp, config/gpu_utils.cpp) only probes libGLESv3_CM/libGLESv3.
    "lib/private/libGLESv3_CM.so": "libGLESv2_emulation.so",
    "lib/zink/libEGL.so": "private/libEGL_zink.so",
    "lib/zink/libEGL.so.1": "private/libEGL_zink.so",
    "lib/zink/libGL.so": "private/libGL_zink.so",
    "lib/zink/libGL.so.1": "private/libGL_zink.so",
    "lib/zink/libGLX.so": "private/libGL_zink.so",
    "lib/zink/libGLX.so.0": "private/libGL_zink.so",
    "lib/zink/libGLESv1_CM.so": "private/libGLESv1_CM_zink.so",
    "lib/zink/libGLESv1_CM.so.1": "private/libGLESv1_CM_zink.so",
    "lib/zink/libGLESv2.so": "private/libGLESv2_zink.so",
    "lib/zink/libGLESv2.so.2": "private/libGLESv2_zink.so",
    "lib/zink/libOpenGL.so": "private/libOpenGL_zink.so",
    "lib/zink/libOpenGL.so.0": "private/libOpenGL_zink.so",
    "lib/zink/libgbm.so": "private/libgbm_zink.so",
    "lib/zink/libgbm.so.1": "private/libgbm_zink.so",
    "lib/zink/private/libgbm.so.1": "libgbm_zink.so",
    "lib/xta64/libdrm.so.2": "../private/libdrm.so.2",
    "lib/xta64/libffi.so.8": "../private/libffi.so.8",
    "lib/xta64/libvulkan.so": "libvulkan.so.1",
    "lib/xta64/libwayland-client.so.0": "../private/libwayland-client.so.0",
    "lib/xta64/libz.so.1": "../private/libz.so.1",
}


def copy_and_strip(strip_bin: str, src: str, dst: str, *, executable: bool) -> None:
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o755 if executable else 0o644)
    elf_audit.run_tool([strip_bin, "--strip-unneeded", dst])


def verify_elf_common(
    readelf_bin: str,
    elf_path: str,
    expected_rpath_pattern: str,
    expected_soname: str = "",
) -> str:
    spec: dict[str, object] = {
        "elf": elf_path,
        "expected_rpath_pattern": expected_rpath_pattern,
        "forbid_runpath": True,
        "forbid_static_tls": True,
        "max_glibc_minor": 38,
    }
    if expected_soname:
        spec["expected_soname"] = expected_soname
    return elf_audit.audit_guest_elf(readelf_bin, spec)


def _verify_single_elf_symbols(readelf_bin: str, name: str, elf_path: str, role: str) -> None:
    if (
        name in _REQUIRED_EXPORTS
        or name in _FORBIDDEN_EXPORT_PREFIXES
        or name == "libasl.graphics.vulkan.so"
    ):
        syms = elf_audit.read_exported_symbols(readelf_bin, elf_path)
        forbidden = _FORBIDDEN_EXPORT_PREFIXES.get(name)
        if forbidden is not None:
            prefix, reason = forbidden
            leaked = sorted(s for s in syms if s.startswith(prefix))
            if leaked:
                raise RuntimeError(f"{name} {reason}: {leaked[:10]}")
        for req in _REQUIRED_EXPORTS.get(name, ()):
            if req not in syms:
                raise RuntimeError(f"{name} missing required symbol {req}")
        if name == "libasl.graphics.vulkan.so":
            for req in (
                "vk_icdGetInstanceProcAddr",
                "vk_icdGetPhysicalDeviceProcAddr",
                "vk_icdNegotiateLoaderICDInterfaceVersion",
            ):
                if req not in syms:
                    raise RuntimeError(f"{name} missing required ICD symbol {req}")
            unexpected_vk = sorted(
                s
                for s in syms
                if not s.startswith("vk_icd") and s not in ("_edata", "__bss_start", "_end")
            )
            if unexpected_vk:
                raise RuntimeError(f"{name} leaked non-ICD public symbols: {unexpected_vk[:10]}")

    if name in _FORBIDDEN_PLT_PREFIXES:
        prefix = _FORBIDDEN_PLT_PREFIXES[name]
        relocs = elf_audit.run_tool([readelf_bin, "-r", "-W", elf_path])
        interposable = sorted(
            {
                p[4].split("@", 1)[0]
                for p in (line.split() for line in relocs.splitlines())
                if len(p) >= 5 and p[2] == "R_AARCH64_JUMP_SLOT" and p[4].startswith(prefix)
            }
        )
        if interposable:
            raise RuntimeError(
                f"{name} has interposable PLT relocations for {prefix}* "
                f"(missing -Wl,-Bsymbolic-functions): {interposable[:10]}"
            )

    if name == "libgallium_zink.so":
        zink_notes = elf_audit.run_tool([readelf_bin, "-n", elf_path])
        if "NT_GNU_BUILD_ID" not in zink_notes:
            raise RuntimeError(
                "libgallium_zink.so missing NT_GNU_BUILD_ID (required by zink disk_cache_init)"
            )

    if role == "zink":
        # Mesa's emulated C11 threads (thrd_busy == 3) share names with glibc's <threads.h>
        # (thrd_busy == 1); any unversioned dynamic mtx_*/cnd_* reference can bind to glibc.
        out = elf_audit.run_tool([readelf_bin, "--dyn-syms", "-W", elf_path])
        leaked = sorted(
            {
                p[7]
                for p in (line.split() for line in out.splitlines())
                if len(p) >= 8 and _C11_THREAD_SYM.search(p[7])
            }
        )
        if leaked:
            raise RuntimeError(f"{name} has unversioned dynamic C11 thread symbols: {leaked[:10]}")


def _cmd_strip_audit(spec: dict[str, Any]) -> None:
    strip_bin: str = spec["strip"]
    readelf_bin: str = spec["readelf"]
    src: str = spec["src"]
    dst: str = spec["dst"]
    name: str = spec["name"]
    role: str = spec["role"]

    copy_and_strip(strip_bin, src, dst, executable=(role == "bin"))
    rpath_pat = _BIN_RPATH_PATTERN if role == "bin" else _PRIVATE_RPATH_PATTERN
    soname = _EXPECTED_PRIVATE_SONAMES.get(name, "") if role == "private" else ""
    verify_elf_common(readelf_bin, dst, rpath_pat, expected_soname=soname)
    _verify_single_elf_symbols(readelf_bin, name, dst, role)


def _cmd_sysroot_one(spec: dict[str, Any]) -> None:
    strip_bin: str = spec["strip"]
    readelf_bin: str = spec["readelf"]
    sysroot: str = spec["sysroot_dir"]
    rel_src: str = spec["rel_src"]
    dst: str = spec["dst"]
    name: str = spec["name"]

    src_path = os.path.realpath(os.path.join(sysroot, rel_src))
    if not os.path.isfile(src_path):
        raise RuntimeError(f"missing sysroot library for {name}: {src_path}")
    copy_and_strip(strip_bin, src_path, dst, executable=False)
    verify_elf_common(readelf_bin, dst, "", expected_soname=name)


def _cmd_pack(spec: dict[str, Any]) -> None:
    out_dir: str = spec["out_dir"]
    manifest_path: str = spec["manifest_out"]

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    for rel_sub in (
        "bin",
        "lib/private",
        "lib/zink/private",
        "lib/xta64",
        "share/mobileglues",
        "share/vulkan/icd.d",
        "licenses",
    ):
        os.makedirs(os.path.join(out_dir, rel_sub), exist_ok=True)

    executables: list[str] = []
    for rel_dst, src in sorted(spec["staged_files"].items()):
        dst = os.path.join(out_dir, rel_dst)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copyfile(src, dst)
        is_exec = rel_dst.startswith("bin/")
        os.chmod(dst, 0o755 if is_exec else 0o644)
        if is_exec:
            executables.append(rel_dst)

    mg_share_dir = os.path.join(out_dir, "share", "mobileglues")
    shutil.copyfile(spec["config_json"], os.path.join(mg_share_dir, "config.json"))
    icd_manifest = {
        "file_format_version": "1.0.0",
        "ICD": {
            "library_path": "/mnt/asl/opt/graphics/lib/private/libasl.graphics.vulkan.so",
            "api_version": "1.4.0",
        },
    }
    icd_path = os.path.join(out_dir, "share", "vulkan", "icd.d", "asl_icd.aarch64.json")
    with open(icd_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(icd_manifest, f, indent=2)
        f.write("\n")
    os.chmod(icd_path, 0o644)
    licenses_dir = os.path.join(out_dir, "licenses")
    for dst_name, src_path in sorted(spec["licenses"].items()):
        shutil.copyfile(src_path, os.path.join(licenses_dir, dst_name))

    write_sha256sums(out_dir)

    os.makedirs(os.path.dirname(manifest_path), exist_ok=True)
    with open(manifest_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(
            {"executables": sorted(executables), "symlinks": dict(sorted(_SYMLINKS.items()))},
            f,
            indent=2,
            sort_keys=True,
        )
        f.write("\n")


def main() -> None:
    mode, spec_path = sys.argv[1:3]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)
    if mode == "strip-audit":
        _cmd_strip_audit(spec)
    elif mode == "sysroot-one":
        _cmd_sysroot_one(spec)
    elif mode == "pack":
        _cmd_pack(spec)
    else:
        raise ValueError(f"unknown pack_bundle mode: {mode!r}")


if __name__ == "__main__":
    main()
