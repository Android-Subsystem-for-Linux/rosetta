"""Graphics regression gate runner (native Android + display container + SF/mtrack audit)."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import threading
import time
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from devtools_common.adb_core import APP_PACKAGE, resolve_adb_bin

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.docker import DockerClient
from ..core.rootfs import TarArchiveBuilder, build_tar_bytes, resolve_glibc_and_busybox
from ..core.stats import file_digest, run_benchmark_rounds, write_json
from ..core.workspace import DeviceWorkspace
from .graphics_compare import (
    GFX_MAX_MTRACK_LEAK_KIB,
    DesktopAuditReport,
    GfxRecord,
    extract_gfx_jsonl,
    parse_egl_mtrack_kib,
    parse_surfaceflinger_layers,
    summarize_native_vs_guest,
)

GRAPHICS_IMAGE_REPO = "rosetta-graphics"
GRAPHICS_IMAGE_TAG = "latest"
GRAPHICS_IMAGE_REF = f"{GRAPHICS_IMAGE_REPO}:{GRAPHICS_IMAGE_TAG}"
GRAPHICS_DIGEST_LABEL = "dev.asl.graphics.digest"


@dataclass
class GraphicsRunner:
    ctx: DeviceContext
    image: str = ""
    container: str = ""
    kms_frames: int = 200
    frames: int = 60
    contexts: int = 48
    guest_elf: str = ""
    android_elf: str = ""
    ws: DeviceWorkspace | None = None
    docker: DockerClient | None = None

    def _build_binaries(self) -> None:
        outputs, _ = bazel_build_outputs(
            self.ctx,
            "",
            "//tests/graphics:gfxbench",
            "//tests/graphics:gfxbench_android",
        )
        self.guest_elf = first_target_output(outputs, "//tests/graphics:gfxbench")
        self.android_elf = first_target_output(outputs, "//tests/graphics:gfxbench_android")

    def _prepare(self, apk_path: str, install_apk: bool) -> dict[str, Any]:
        assert self.ws is not None
        if install_apk:
            self.ws.adb.install_apk(apk_path, allow_test=False)
        self.ws.adb.ensure_screen_awake()
        self.ws.start_main_activity()
        self.ws.push(self.android_elf, "gfxbench_android")
        meta = self.ctx.collect_device_meta(self.ws.adb, APP_PACKAGE, require_apk=True)
        identity = meta.gfx_identity()
        identity["guest_sha256"] = file_digest(self.guest_elf)
        identity["android_sha256"] = file_digest(self.android_elf)
        return identity

    def _image_content_digest(self, libc_path: str, busybox_path: str) -> str:
        h = hashlib.sha256()
        for label, p in (
            ("libc", libc_path),
            ("busybox", busybox_path),
            ("gfxbench", self.guest_elf),
        ):
            h.update(f"{label}={file_digest(p)}\n".encode())
        return h.hexdigest()[:24]

    def _import_minimal_image(self) -> None:
        assert self.docker is not None
        libc_path, busybox_path = resolve_glibc_and_busybox(self.ctx)

        def _build(b: TarArchiveBuilder) -> None:
            b.add_glibc_and_busybox(self.ctx, applets=("sh", "sleep", "touch", "rm", "cat", "ls"))
            b.add_file("bin/gfxbench", self.guest_elf)

        self.docker.ensure_image(
            repo=GRAPHICS_IMAGE_REPO,
            tag=GRAPHICS_IMAGE_TAG,
            digest_label=GRAPHICS_DIGEST_LABEL,
            digest=self._image_content_digest(libc_path, busybox_path),
            log_prefix="graphics",
            build_tar=_build,
            timeout=120.0,
        )

    def _run_native_core(self) -> list[str]:
        assert self.ws is not None
        argv = self.ctx.taskset(
            [
                self.ws.path("gfxbench_android"),
                "--suite",
                "core",
                "--contexts",
                str(self.contexts),
                "--frames",
                str(self.frames),
            ]
        )
        _, stdout, stderr = self.ws.adb.shell_capture(argv)
        lines = extract_gfx_jsonl(stdout)
        if not lines:
            raise RuntimeError(f"native gfxbench produced no JSONL records; stderr={stderr}")
        return lines

    def _run_one_shot(self, tag: str, cmd: Sequence[str]) -> tuple[str, str, str]:
        assert self.docker is not None
        stdout, stderr, code = self.docker.run_container(
            self.image,
            cmd,
            labels={"dev.asl.display": "true"},
            timeout=180.0,
        )
        err_msg = f"container {tag} exited with status {code}" if code != 0 else ""
        return stdout, stderr, err_msg

    def _run_display_cmd(self, timeout_sec: float, *args: str) -> None:
        assert self.ws is not None
        argv = self.ws.adb.devtools_argv(self.ctx.cli(), "display", *args)
        res = subprocess.run(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=timeout_sec,
            check=False,
        )
        if res.returncode != 0:
            detail = res.stdout.decode("utf-8", errors="replace").strip()
            raise RuntimeError(
                f"devtools display {' '.join(args)}: exit {res.returncode} ({detail})"
            )

    def _wait_display_surface(self, timeout_sec: float = 12.0) -> None:
        assert self.ws is not None
        deadline = time.monotonic() + timeout_sec
        marker = f"SurfaceView[{APP_PACKAGE}/"
        while time.monotonic() < deadline:
            try:
                out = self.ws.adb.shell("dumpsys", "SurfaceFlinger")
                if marker in out:
                    time.sleep(0.6)
                    return
            except Exception:
                pass
            time.sleep(0.25)
        raise RuntimeError(
            f"timed out after {timeout_sec:.0f}s waiting for {marker} to attach in SurfaceFlinger"
        )

    def _sample_sf_layers(self) -> tuple[int, int]:
        assert self.ws is not None
        try:
            out = self.ws.adb.shell("dumpsys", "SurfaceFlinger")
            return parse_surfaceflinger_layers(out)
        except Exception:
            return 0, 0

    def _sample_employee_egl_mtrack_kib(self) -> int:
        assert self.ws is not None
        ps_out = self.ws.adb.shell("ps", "-A", "-o", "PID,NAME")
        total = 0
        employees = 0
        matched = 0
        for line in ps_out.splitlines():
            fields = line.split()
            if len(fields) < 2 or not fields[1].startswith(f"{APP_PACKAGE}:employee"):
                continue
            employees += 1
            mem_out = self.ws.adb.shell("dumpsys", "meminfo", fields[0])
            val = parse_egl_mtrack_kib(mem_out)
            if val is not None:
                matched += 1
                total += val
        if employees == 0:
            raise RuntimeError(
                f"no {APP_PACKAGE}:employee processes found while sampling EGL mtrack"
            )
        if matched == 0:
            raise RuntimeError(
                f"none of {employees} {APP_PACKAGE}:employee processes reported EGL mtrack"
            )
        return total

    def _exec_kms_case(self, cid: str, gfx_bin: str, case_name: str) -> str:
        assert self.docker is not None
        lock = threading.Lock()
        started = False
        audited = False
        layer_max = 0
        fallback_max = 0
        thread_ref: list[threading.Thread] = []

        def _audit_worker() -> None:
            nonlocal audited, layer_max, fallback_max
            for _ in range(3):
                layers, fallbacks = self._sample_sf_layers()
                with lock:
                    audited = True
                    layer_max = max(layer_max, layers)
                    fallback_max = max(fallback_max, fallbacks)
                time.sleep(0.15)

        def _on_stderr_line(line: str) -> None:
            nonlocal started
            if f"KMS_ACTIVE {case_name}" not in line:
                return
            with lock:
                if started:
                    return
                started = True
            t = threading.Thread(target=_audit_worker, daemon=True)
            thread_ref.append(t)
            t.start()

        exec_err: Exception | None = None
        stdout = ""
        stderr = ""
        try:
            stdout, stderr = self.docker.exec_container_stream(
                cid,
                [gfx_bin, "--suite", f"case:{case_name}", "--kms-frames", str(self.kms_frames)],
                timeout=120.0,
                on_stderr_line=_on_stderr_line,
            )
        except Exception as exc:
            exec_err = exc
        for t in thread_ref:
            t.join(timeout=5.0)

        lines = extract_gfx_jsonl(stdout)
        if not lines:
            if exec_err is not None:
                raise RuntimeError(
                    f"{case_name} produced no JSONL (stderr={stderr}): {exec_err}"
                ) from exec_err
            raise RuntimeError(f"{case_name} produced no JSONL (stderr={stderr})")
        rec = GfxRecord.from_json(json.loads(lines[0]))
        if exec_err is not None and rec.ok:
            rec.ok = False
            rec.error = str(exec_err)
        with lock:
            was_audited, l_count, f_count = audited, layer_max, fallback_max
        if not was_audited:
            l_count, f_count = self._sample_sf_layers()
        rec.sf_asl_layer = l_count
        rec.sf_asl_fallback = f_count
        if l_count == 0 and f_count == 0:
            rec.ok = False
            rec.error = (
                "surface_not_attached: SurfaceFlinger observed neither AslLayer-0 nor AslFallback"
            )
        return json.dumps(rec.to_json(), separators=(",", ":"))

    def _run_attached_kms_and_leak(self) -> list[str]:
        assert self.ws is not None and self.docker is not None
        cid = self.container
        owned_cid = False
        gfx_bin = "/bin/gfxbench"
        if not cid:
            cid = self.docker.create_container(
                self.image, ["/bin/sh", "-c", "sleep 600"], labels={"dev.asl.display": "true"}
            )
            owned_cid = True
            self.docker.start_container(cid)
        else:
            tar_bytes = build_tar_bytes(0, 0, lambda b: b.add_file("gfxbench", self.guest_elf))
            self.docker.put_archive(cid, "/tmp", tar_bytes)
            gfx_bin = "/tmp/gfxbench"
        try:
            self.ws.adb.ensure_screen_awake()
            self._run_display_cmd(30.0, "open", cid, "--name", "graphics")
            try:
                self._wait_display_surface(12.0)
                lines = [
                    self._exec_kms_case(cid, gfx_bin, case_name)
                    for case_name in ("kms_scanout_xrgb8888", "kms_scanout_abgr8888")
                ]
                self.docker.exec_container(
                    cid, [gfx_bin, "--suite", "leak-cycles", "--leak-cycles", "1"], timeout=60.0
                )
                time.sleep(0.5)
                before_kib = self._sample_employee_egl_mtrack_kib()
                self.docker.exec_container(
                    cid, [gfx_bin, "--suite", "leak-cycles", "--leak-cycles", "8"], timeout=120.0
                )
                time.sleep(1.0)
                after_kib = self._sample_employee_egl_mtrack_kib()
                delta_kib = after_kib - before_kib
                leak_rec = GfxRecord(
                    suite="gfx",
                    case="egl_mtrack_leak",
                    ok=delta_kib <= GFX_MAX_MTRACK_LEAK_KIB,
                    mtrack_before_kib=before_kib,
                    mtrack_after_kib=after_kib,
                    mtrack_delta_kib=delta_kib,
                )
                lines.append(json.dumps(leak_rec.to_json(), separators=(",", ":")))
                return lines
            finally:
                try:
                    self._run_display_cmd(15.0, "close")
                except Exception:
                    pass
        finally:
            if owned_cid:
                self.docker.remove_container(cid)
            else:
                try:
                    self.docker.exec_container(cid, ["/bin/rm", "-f", gfx_bin], timeout=15.0)
                except Exception:
                    pass

    def _run_guest_suite(self) -> list[str]:
        lines: list[str] = []
        jobs = (
            (
                "core",
                "core suite",
                [
                    "/bin/gfxbench",
                    "--suite",
                    "core",
                    "--contexts",
                    str(self.contexts),
                    "--frames",
                    str(self.frames),
                ],
            ),
            (
                "desktop-gl",
                "desktop_gl_mobileglues",
                [
                    "/bin/gfxbench",
                    "--suite",
                    "case:desktop_gl_mobileglues",
                    "--frames",
                    str(self.frames),
                ],
            ),
            (
                "persistent-buf",
                "persistent_buffer_storage",
                [
                    "/bin/gfxbench",
                    "--suite",
                    "case:persistent_buffer_storage",
                    "--frames",
                    str(self.frames),
                ],
            ),
        )
        for tag, desc, cmd in jobs:
            out, err_out, err_msg = self._run_one_shot(tag, cmd)
            parsed = extract_gfx_jsonl(out)
            if err_msg and not parsed:
                raise RuntimeError(f"guest {desc} failed: {err_msg}\nstderr: {err_out}")
            if err_out.strip():
                print(err_out.strip(), file=sys.stderr)
            lines.extend(parsed)
        lines.extend(self._run_attached_kms_and_leak())
        return lines

    def _audit_desktop(self, kind: str) -> DesktopAuditReport:
        assert self.ws is not None
        layers, fallbacks = self._sample_sf_layers()
        try:
            log_out = self.ws.adb.shell("logcat", "-d", "-t", "500")
        except Exception:
            log_out = ""
        try:
            top_out = self.ws.adb.shell("top", "-b", "-n", "1")
        except Exception:
            top_out = ""
        snippet = [line for line in top_out.splitlines() if line.strip()][:12]
        return DesktopAuditReport(
            desktop=kind,
            sf_asl_layer=layers,
            sf_asl_fallback=fallbacks,
            egl_bad_alloc_hits=log_out.count("EGL_BAD_ALLOC"),
            offscreen_no_fbo_hits=log_out.count("OffscreenQuickView has no fbo"),
            gl_error_0x500_hits=log_out.count("GL error 0x500"),
            top_snippet=snippet,
        )

    def execute(self, apk_path: str, install_apk: bool, rounds: int, desktop: str) -> None:
        self._build_binaries()
        with DeviceWorkspace.open(self.ctx) as ws:
            self.ws = ws
            identity = self._prepare(apk_path, install_apk)
            identity.update(
                {
                    "rounds": rounds,
                    "frames": self.frames,
                    "kms_frames": self.kms_frames,
                    "contexts": self.contexts,
                }
            )
            write_json(os.path.join(self.ctx.report, "identity.json"), identity)
            with DockerClient.connect(
                self.ctx.serial, adb_bin=resolve_adb_bin(self.ctx.root)
            ) as docker:
                self.docker = docker
                if not self.image:
                    self._import_minimal_image()
                    self.image = GRAPHICS_IMAGE_REF
                all_tables: list[str] = []
                last_guest_path = ""
                paths: dict[str, str] = {}

                def _run_side(round_idx: int, _item: str, side: str) -> None:
                    lines = self._run_native_core() if side == "native" else self._run_guest_suite()
                    out_path = os.path.join(self.ctx.report, f"{side}-{round_idx}.jsonl")
                    Path(out_path).write_text("\n".join(lines) + "\n", encoding="utf-8")
                    paths[side] = out_path
                    print(
                        f"graphics round {round_idx} {side} -> {out_path} ({len(lines)} records)",
                        file=sys.stderr,
                    )

                def _on_round_end(round_idx: int) -> None:
                    nonlocal last_guest_path
                    last_guest_path = paths["guest"]
                    table = summarize_native_vs_guest(paths["native"], paths["guest"])
                    all_tables.append(f"## round {round_idx} (native vs guest)\n\n{table}")

                run_benchmark_rounds(rounds, (), ("native", "guest"), _run_side, _on_round_end)
            if desktop:
                audit = self._audit_desktop(desktop)
                write_json(os.path.join(self.ctx.report, "desktop-audit.json"), audit)
                all_tables.append(f"## desktop audit ({desktop})\n\n{audit.summary()}")
            summary = "\n\n".join(all_tables)
            print(summary)
            print(f"graphics guest jsonl: {last_guest_path}", file=sys.stderr)
            Path(self.ctx.report, "summary.txt").write_text(summary + "\n", encoding="utf-8")


def run_graphics(
    ctx: DeviceContext,
    *,
    apk: str,
    rounds: int,
    frames: int,
    kms_frames: int,
    contexts: int,
    image: str,
    container: str,
    desktop: str | None,
) -> None:
    runner = GraphicsRunner(
        ctx=ctx,
        image=image,
        container=container,
        kms_frames=kms_frames,
        frames=frames,
        contexts=contexts,
    )
    runner.execute(ctx.path(apk) if apk else "", bool(apk), rounds, desktop or "")
