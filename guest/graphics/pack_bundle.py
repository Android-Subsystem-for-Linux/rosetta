"""Stages the guest graphics runtime bundle (`libasl.graphics.{egl,gbm,vulkan}.so`,
gfxstream guest libs, `libmobileglues.so`, runtime config & licenses), emits a manifest JSON
for EROFS execute bits and symlinks, runs ELF audits, writes SHA256SUMS, and merges static
graphics assets into the layer root."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import re
import shutil
import sys
from collections.abc import Mapping, Sequence
from typing import Any, Protocol


class _ElfAuditModule(Protocol):
    def run_tool(self, args: Sequence[str]) -> str: ...
    def audit_guest_elf(self, readelf_bin: str, spec: Mapping[str, Any]) -> str: ...
    def read_exported_symbols(self, readelf_bin: str, elf_path: str) -> set[str]: ...


def load_elf_audit(path: str) -> _ElfAuditModule:
    mod_spec = importlib.util.spec_from_file_location("elf_audit", path)
    if mod_spec is None or mod_spec.loader is None:
        raise RuntimeError(f"failed to load elf_audit module from {path}")
    mod: Any = importlib.util.module_from_spec(mod_spec)
    mod_spec.loader.exec_module(mod)
    return mod  # type: ignore[no-any-return]


def copy_and_strip(elf_audit: _ElfAuditModule, strip_bin: str, src: str, dst: str) -> None:
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o755)
    elf_audit.run_tool([strip_bin, "--strip-unneeded", dst])


def verify_elf_common(
    elf_audit: _ElfAuditModule,
    readelf_bin: str,
    elf_path: str,
    expected_rpath_pattern: str,
    expected_soname: str = "",
) -> str:
    spec: dict[str, Any] = {
        "elf": elf_path,
        "expected_rpath_pattern": expected_rpath_pattern,
        "forbid_runpath": True,
        "forbid_static_tls": True,
        "max_glibc_minor": 38,
    }
    if expected_soname:
        spec["expected_soname"] = expected_soname
    return elf_audit.audit_guest_elf(readelf_bin, spec)


def verify_symbol_isolation(elf_audit: _ElfAuditModule, readelf_bin: str, private_dir: str) -> None:
    mg_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(private_dir, "libmobileglues.so")
    )
    leaked_egl = sorted(s for s in mg_syms if s.startswith("egl"))
    if leaked_egl:
        raise RuntimeError(
            f"libmobileglues.so must not export public EGL symbols: {leaked_egl[:10]}"
        )
    for req in (
        "mg_egl_dispatch",
        "glActiveTextureARB",
        "glEGLImageTargetTexture2DOES",
        "glEGLImageTargetRenderbufferStorageOES",
        "glXChooseFBConfig",
        "glXMakeCurrent",
    ):
        if req not in mg_syms:
            raise RuntimeError(f"libmobileglues.so missing required {req} symbol")

    egl_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(private_dir, "libasl.graphics.egl.so")
    )
    leaked_gl = sorted(s for s in egl_syms if s.startswith("gl"))
    if leaked_gl:
        raise RuntimeError(
            f"libasl.graphics.egl.so must not export public GL symbols: {leaked_gl[:10]}"
        )
    for req in ("eglCreateImageKHR", "eglQueryDmaBufFormatsEXT", "eglQueryDevicesEXT"):
        if req not in egl_syms:
            raise RuntimeError(f"libasl.graphics.egl.so missing required symbol {req}")

    gbm_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(private_dir, "libasl.graphics.gbm.so")
    )
    for req in ("gbm_create_device", "gbm_bo_create_with_modifiers", "gbm_bo_get_fd"):
        if req not in gbm_syms:
            raise RuntimeError(f"libasl.graphics.gbm.so missing required symbol {req}")

    gles_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(private_dir, "libGLESv2_emulation.so")
    )
    for req in (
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
        "glQueryCounterEXT",
        "glPolygonModeNV",
    ):
        if req not in gles_syms:
            raise RuntimeError(f"libGLESv2_emulation.so missing required symbol {req}")

    vk_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(private_dir, "libasl.graphics.vulkan.so")
    )
    for req in (
        "vk_icdGetInstanceProcAddr",
        "vk_icdGetPhysicalDeviceProcAddr",
        "vk_icdNegotiateLoaderICDInterfaceVersion",
    ):
        if req not in vk_syms:
            raise RuntimeError(f"libasl.graphics.vulkan.so missing required ICD symbol {req}")
    unexpected_vk = sorted(
        s
        for s in vk_syms
        if not s.startswith("vk_icd") and s not in ("_edata", "__bss_start", "_end")
    )
    if unexpected_vk:
        raise RuntimeError(
            f"libasl.graphics.vulkan.so leaked non-ICD public symbols: {unexpected_vk[:10]}"
        )


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def main() -> None:
    spec_path, out_dir, manifest_path = sys.argv[1:4]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)

    strip_bin = spec["strip"]
    readelf_bin = spec["readelf"]
    elf_audit = load_elf_audit(spec["elf_audit"])
    sysroot = spec["sysroot_dir"]

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    bundle_dir = out_dir
    bin_dir = os.path.join(bundle_dir, "bin")
    lib_dir = os.path.join(bundle_dir, "lib")
    private_dir = os.path.join(lib_dir, "private")
    zink_dir = os.path.join(lib_dir, "zink")
    zink_private_dir = os.path.join(zink_dir, "private")
    dri_dir = os.path.join(lib_dir, "dri")
    xta64_dir = os.path.join(lib_dir, "xta64")
    mg_share_dir = os.path.join(bundle_dir, "share", "mobileglues")
    icd_dir = os.path.join(bundle_dir, "share", "vulkan", "icd.d")
    licenses_dir = os.path.join(bundle_dir, "licenses")
    for d in (
        bin_dir,
        lib_dir,
        private_dir,
        zink_dir,
        zink_private_dir,
        dri_dir,
        xta64_dir,
        mg_share_dir,
        icd_dir,
        licenses_dir,
    ):
        os.makedirs(d, exist_ok=True)

    # 1. Core guest GL/EGL/Vulkan libraries (all private runtimes isolated inside lib/private/)
    copy_and_strip(
        elf_audit, strip_bin, spec["mobileglues"], os.path.join(private_dir, "libmobileglues.so")
    )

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
        (
            "libz.so.1",
            os.path.join("usr", "lib", "aarch64-linux-gnu", "libz.so.1"),
        ),
    ]
    for rt, rel_src in sysroot_rts:
        copy_and_strip(
            elf_audit, strip_bin, os.path.join(sysroot, rel_src), os.path.join(private_dir, rt)
        )

    # Isolated ARM64 Vulkan/Wayland/X11/XCB runtime closure for Box64 (BOX64_LD_LIBRARY_PATH)
    # and fallback RPATH of Zink/Vulkan WSI in minimal Wayland-only containers.
    xta64_sysroot_rts = [
        "libvulkan.so.1",
        "libwayland-cursor.so.0",
        "libwayland-egl.so.1",
        "libwayland-server.so.0",
        "libX11.so.6",
        "libX11-xcb.so.1",
        "libXext.so.6",
        "libXfixes.so.3",
        "libXrender.so.1",
        "libXxf86vm.so.1",
        "libXau.so.6",
        "libXdmcp.so.6",
        "libxcb.so.1",
        "libxcb-glx.so.0",
        "libxcb-dri3.so.0",
        "libxcb-present.so.0",
        "libxcb-sync.so.1",
        "libxcb-xfixes.so.0",
        "libxcb-shm.so.0",
        "libxcb-randr.so.0",
        "libxcb-render.so.0",
        "libxcb-shape.so.0",
        "libxcb-composite.so.0",
        "libxcb-res.so.0",
        "libxcb-cursor.so.0",
        "libxcb-render-util.so.0",
        "libxcb-image.so.0",
        "libxcb-util.so.1",
        "libxshmfence.so.1",
        "libbsd.so.0",
        "libmd.so.0",
        "libva.so.2",
        "libva-drm.so.2",
        "libva-wayland.so.2",
    ]
    sysroot_lib_dir = os.path.join(sysroot, "usr", "lib", "aarch64-linux-gnu")
    for soname in xta64_sysroot_rts:
        src_path = os.path.realpath(os.path.join(sysroot_lib_dir, soname))
        if not os.path.isfile(src_path):
            raise RuntimeError(f"missing sysroot library for {soname}: {src_path}")
        copy_and_strip(elf_audit, strip_bin, src_path, os.path.join(xta64_dir, soname))

    private_libs = spec["private_libs"]
    for name, src in sorted(private_libs.items()):
        copy_and_strip(elf_audit, strip_bin, src, os.path.join(private_dir, name))

    zink_libs = spec["zink_libs"]
    for name, src in sorted(zink_libs.items()):
        copy_and_strip(elf_audit, strip_bin, src, os.path.join(zink_private_dir, name))

    dri_libs = spec["dri_libs"]
    for name, src in sorted(dri_libs.items()):
        copy_and_strip(elf_audit, strip_bin, src, os.path.join(dri_dir, name))

    bin_exes = spec.get("bin_exes", {})
    for name, src in sorted(bin_exes.items()):
        copy_and_strip(elf_audit, strip_bin, src, os.path.join(bin_dir, name))

    # 2. Complete ELF audits for GL/EGL/Vulkan/Zink/VA-API/xta64 libraries
    verify_elf_common(
        elf_audit,
        readelf_bin,
        os.path.join(private_dir, "libmobileglues.so"),
        r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*",
    )
    for rt, _ in sysroot_rts:
        verify_elf_common(elf_audit, readelf_bin, os.path.join(private_dir, rt), "")
    for soname in xta64_sysroot_rts:
        verify_elf_common(elf_audit, readelf_bin, os.path.join(xta64_dir, soname), "")
    expected_private_sonames = {
        "libasl.graphics.egl.so": "libasl.graphics.egl.so",
        "libasl.graphics.gbm.so": "libgbm.so.1",
        "libasl.graphics.vulkan.so": "libasl.graphics.vulkan.so",
    }
    for name in sorted(private_libs):
        verify_elf_common(
            elf_audit,
            readelf_bin,
            os.path.join(private_dir, name),
            r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*",
            expected_soname=expected_private_sonames.get(name, ""),
        )
    for name in sorted(zink_libs):
        verify_elf_common(
            elf_audit,
            readelf_bin,
            os.path.join(zink_private_dir, name),
            r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*",
        )
    for name in sorted(dri_libs):
        verify_elf_common(
            elf_audit,
            readelf_bin,
            os.path.join(dri_dir, name),
            r".*\$ORIGIN:\$ORIGIN/private:\$ORIGIN/\.\..*",
            expected_soname=name,
        )
    for name in sorted(bin_exes):
        verify_elf_common(
            elf_audit,
            readelf_bin,
            os.path.join(bin_dir, name),
            r"\$ORIGIN/\.\./lib/private:\$ORIGIN/\.\./lib/xta64",
        )
    va_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(dri_dir, "asl_drv_video.so")
    )
    for req in ("__vaDriverInit_1_14", "__vaDriverInit_1_20", "__vaDriverInit_1_22"):
        if req not in va_syms:
            raise RuntimeError(f"asl_drv_video.so missing required VA-API entry {req}")
    verify_symbol_isolation(elf_audit, readelf_bin, private_dir)

    zink_notes = elf_audit.run_tool(
        [readelf_bin, "-n", os.path.join(zink_private_dir, "libgallium_zink.so")]
    )
    if "NT_GNU_BUILD_ID" not in zink_notes:
        raise RuntimeError(
            "libgallium_zink.so missing NT_GNU_BUILD_ID (required by zink disk_cache_init)"
        )

    # Mesa's emulated C11 threads (thrd_busy == 3) share names with glibc's <threads.h>
    # (thrd_busy == 1); any unversioned dynamic mtx_*/cnd_* reference can bind to glibc.
    c11_thread_sym = re.compile(r"^(mtx|cnd|thrd|tss)_|^call_once$")
    for name in sorted(zink_libs):
        out = elf_audit.run_tool(
            [readelf_bin, "--dyn-syms", "-W", os.path.join(zink_private_dir, name)]
        )
        leaked = sorted(
            {
                p[7]
                for p in (line.split() for line in out.splitlines())
                if len(p) >= 8 and c11_thread_sym.search(p[7])
            }
        )
        if leaked:
            raise RuntimeError(f"{name} has unversioned dynamic C11 thread symbols: {leaked[:10]}")

    zink_gl_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(zink_private_dir, "libGL_zink.so")
    )
    for req in ("glXCreateContext", "glXGetProcAddress", "glGetString"):
        if req not in zink_gl_syms:
            raise RuntimeError(f"libGL_zink.so missing required symbol {req}")
    zink_egl_syms = elf_audit.read_exported_symbols(
        readelf_bin, os.path.join(zink_private_dir, "libEGL_zink.so")
    )
    for req in ("eglGetDisplay", "eglCreateContext", "eglSwapBuffers"):
        if req not in zink_egl_syms:
            raise RuntimeError(f"libEGL_zink.so missing required symbol {req}")

    # 3. Config, Vulkan ICD manifest, licenses, and SHA256SUMS over guest-visible graphics files
    shutil.copyfile(spec["config_json"], os.path.join(mg_share_dir, "config.json"))
    icd_manifest = {
        "file_format_version": "1.0.0",
        "ICD": {
            "library_path": "/mnt/asl/opt/graphics/lib/private/libasl.graphics.vulkan.so",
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

    # 5. EROFS manifest JSON (explicit execute bits + real symlinks; lives outside the layer tree)
    executables = sorted(
        [
            f"lib/private/{name}"
            for name in ["libmobileglues.so"]
            + list(private_libs.keys())
            + [rt for rt, _ in sysroot_rts]
        ]
        + [f"lib/zink/private/{name}" for name in zink_libs.keys()]
        + [f"lib/dri/{name}" for name in dri_libs.keys()]
        + [f"lib/xta64/{soname}" for soname in xta64_sysroot_rts]
        + [f"bin/{name}" for name in ["asl-desktop-session"] + sorted(bin_exes.keys())]
    )
    symlinks = {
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
        "lib/private/libEGL.so.19": "libasl.graphics.egl.so",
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
    os.makedirs(os.path.dirname(manifest_path), exist_ok=True)
    with open(manifest_path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(
            {"executables": executables, "symlinks": dict(sorted(symlinks.items()))},
            f,
            indent=2,
            sort_keys=True,
        )
        f.write("\n")


if __name__ == "__main__":
    main()
