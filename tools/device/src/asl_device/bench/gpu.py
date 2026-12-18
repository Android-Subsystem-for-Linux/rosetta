"""Public GPU benchmark runner (GFXBench 4.0, GFXBench 5.0, vkmark)."""

from __future__ import annotations

import hashlib
import os
import subprocess
import sys
import tempfile
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path

from devtools_common.adb_core import APP_PACKAGE, resolve_adb_bin
from devtools_common.subprocess_util import shell_quote

from ..core.bazel import bazel_build_outputs, first_target_output
from ..core.context import DeviceContext
from ..core.docker import DockerClient
from ..core.rootfs import TarArchiveBuilder, resolve_glibc_and_busybox, write_tar_file
from ..core.stats import file_stamp, run_benchmark_rounds, write_json
from ..core.workspace import DeviceWorkspace
from .gpu_gfxbench import (
    GFXBENCH4_GUEST_DATA_DIR,
    GFXBENCH4_NATIVE_DATA_DIR,
    GFXBENCH5_GUEST_DATA_DIR,
    GFXBENCH5_NATIVE_DATA_DIR,
    GPUBENCH_DIGEST_LABEL,
    GPUBENCH_PERSISTENT_DIR,
    parse_gfxbench4_scenes,
    parse_gfxbench5_scenes,
    parse_gfxbench_output,
    resolve_gfxbench_texture_type,
    validate_gfxbench_options,
)
from .gpu_report import (
    MarkRunResult,
    MarkSceneResult,
    parse_vkmark_output,
    summarize_gpubench,
)

GPUBENCH_IMAGE_REPO = "rosetta-gpubench"
GPUBENCH_IMAGE_TAG = "latest"
GPUBENCH_IMAGE_REF = f"{GPUBENCH_IMAGE_REPO}:{GPUBENCH_IMAGE_TAG}"

_TARGET_GFXBENCH4_ANDROID = "//tests/bench/gpu:gfxbench4_android"
_TARGET_GFXBENCH4_LINUX = "//tests/bench/gpu:gfxbench4_linux"
_TARGET_GFXBENCH4_DATA_TAR = "//tests/bench/gpu:gfxbench4_data_tar"
_TARGET_GFXBENCH5_ANDROID = "//tests/bench/gpu:gfxbench5_android"
_TARGET_GFXBENCH5_LINUX = "//tests/bench/gpu:gfxbench5_linux"
_TARGET_GFXBENCH5_DATA_TAR = "//tests/bench/gpu:gfxbench5_data_tar"
_TARGET_VKMARK_ANDROID = "//tests/bench/gpu:vkmark_android"
_TARGET_VKMARK_LINUX = "//tests/bench/gpu:vkmark_linux"
_TARGET_OFFSCREEN_ANDROID = "//tests/bench/gpu:vkmark_offscreen_android"
_TARGET_OFFSCREEN_LINUX = "//tests/bench/gpu:vkmark_offscreen_linux"
_TARGET_VKMARK_DATA_TAR = "//tests/bench/gpu:vkmark_data_tar"
_TARGET_ANDROID_LIBCXX = "//tests/bench/gpu:android_libcxx_shared"

VKMARK_DEFAULT_BENCHMARKS: tuple[str, ...] = (
    "vertex:device-local=true",
    "vertex:device-local=false",
    "texture:anisotropy=0",
    "texture:anisotropy=16",
    "shading:shading=gouraud",
    "shading:shading=blinn-phong-inf",
    "shading:shading=phong",
    "shading:shading=cel",
    "effect2d:kernel=edge",
    "effect2d:kernel=blur",
    "desktop",
    "cube",
    "clear",
)


@dataclass
class GPUBenchRunner:
    ctx: DeviceContext
    suite: str
    scenes: list[str]
    scenes5: list[str]
    play_time_ms: int
    texture_type: str
    size: str
    duration: int
    rounds: int
    ws: DeviceWorkspace | None = None
    docker: DockerClient | None = None
    artifacts: dict[str, str] = field(default_factory=dict)

    def _has_suite(self, name: str) -> bool:
        return self.suite in ("all", name)

    def _build_artifacts(self) -> None:
        targets = [_TARGET_ANDROID_LIBCXX]
        if self._has_suite("gfxbench4"):
            targets.extend(
                [_TARGET_GFXBENCH4_ANDROID, _TARGET_GFXBENCH4_LINUX, _TARGET_GFXBENCH4_DATA_TAR]
            )
        if self._has_suite("gfxbench5"):
            targets.extend(
                [_TARGET_GFXBENCH5_ANDROID, _TARGET_GFXBENCH5_LINUX, _TARGET_GFXBENCH5_DATA_TAR]
            )
        if self._has_suite("vkmark"):
            targets.extend(
                [
                    _TARGET_VKMARK_ANDROID,
                    _TARGET_VKMARK_LINUX,
                    _TARGET_OFFSCREEN_ANDROID,
                    _TARGET_OFFSCREEN_LINUX,
                    _TARGET_VKMARK_DATA_TAR,
                ]
            )
        outputs, _ = bazel_build_outputs(self.ctx, "", *targets)
        self.artifacts = {tgt: first_target_output(outputs, tgt) for tgt in targets}

    def _prepare_native_data_cache(
        self,
        label: str,
        tar_path: str,
        dest_dir: str,
        remote_tar_name: str,
    ) -> None:
        assert self.ws is not None
        stamp = file_stamp(tar_path)
        stamp_file = f"{dest_dir}/.stamp"
        try:
            existing = self.ws.adb.shell("cat", stamp_file)
            if existing.strip() == stamp:
                self.ws.adb.shell("test", "-d", f"{dest_dir}/config")
                print(
                    f"gpubench: reusing cached native {label} data ({stamp[:16]})",
                    file=sys.stderr,
                )
                return
        except Exception:
            pass
        print(f"gpubench: pushing and extracting {label} data to {dest_dir}...", file=sys.stderr)
        remote_tar = f"{GPUBENCH_PERSISTENT_DIR}/{remote_tar_name}"
        quoted_dir = shell_quote([dest_dir])
        self.ws.adb.shell("sh", "-c", f"rm -rf {quoted_dir} && mkdir -p {quoted_dir}")
        self.ws.adb.output("push", tar_path, remote_tar)
        try:
            self.ws.adb.shell("tar", "-xf", remote_tar, "-C", dest_dir)
        finally:
            try:
                self.ws.adb.shell("rm", "-f", remote_tar)
            except Exception:
                pass
        self.ws.adb.shell(
            "sh",
            "-c",
            f"printf '%s\\n' {shell_quote([stamp])} > {shell_quote([stamp_file])}",
        )

    def _prepare_device(self) -> None:
        assert self.ws is not None
        self.ws.adb.ensure_screen_awake()
        self.ws.start_main_activity()
        self.ws.adb.shell("mkdir", "-p", self.ws.path("ws"), self.ws.path("vkmark-data"))
        self.ws.push(self.artifacts[_TARGET_ANDROID_LIBCXX], "libc++_shared.so")
        chmod_paths: list[str] = []
        if self._has_suite("gfxbench4"):
            self.ws.push(self.artifacts[_TARGET_GFXBENCH4_ANDROID], "gfxbench4")
            chmod_paths.append(self.ws.path("gfxbench4"))
            self._prepare_native_data_cache(
                "gfxbench4",
                self.artifacts[_TARGET_GFXBENCH4_DATA_TAR],
                GFXBENCH4_NATIVE_DATA_DIR,
                "gfxbench4_data.tar",
            )
        if self._has_suite("gfxbench5"):
            self.ws.push(self.artifacts[_TARGET_GFXBENCH5_ANDROID], "gfxbench5")
            chmod_paths.append(self.ws.path("gfxbench5"))
            self._prepare_native_data_cache(
                "gfxbench5",
                self.artifacts[_TARGET_GFXBENCH5_DATA_TAR],
                GFXBENCH5_NATIVE_DATA_DIR,
                "gfxbench5_data.tar",
            )
        if self._has_suite("vkmark"):
            self.ws.push(self.artifacts[_TARGET_VKMARK_ANDROID], "vkmark")
            self.ws.push(self.artifacts[_TARGET_OFFSCREEN_ANDROID], "ws/offscreen.so")
            chmod_paths.extend([self.ws.path("vkmark"), self.ws.path("ws/offscreen.so")])
            self.ws.push(self.artifacts[_TARGET_VKMARK_DATA_TAR], "vkmark_data.tar")
            self.ws.adb.shell(
                "tar", "-xf", self.ws.path("vkmark_data.tar"), "-C", self.ws.path("vkmark-data")
            )
            try:
                self.ws.adb.shell("rm", "-f", self.ws.path("vkmark_data.tar"))
            except Exception:
                pass
        if chmod_paths:
            self.ws.adb.shell("chmod", "755", *chmod_paths)
        meta = self.ctx.collect_device_meta(self.ws.adb, APP_PACKAGE, require_apk=False)
        identity = meta.gfx_identity()
        identity.update(
            {
                "suite": self.suite,
                "scenes": list(self.scenes),
                "scenes5": list(self.scenes5),
                "play_time_ms": self.play_time_ms,
                "texture_type": self.texture_type,
                "size": self.size,
                "duration": self.duration,
                "rounds": self.rounds,
                "mask": self.ctx.mask,
            }
        )
        write_json(os.path.join(self.ctx.report, "identity.json"), identity)

    def _image_content_digest(self, libc_path: str, busybox_path: str) -> str:
        h = hashlib.sha256()
        h.update(f"suite={self.suite}\n".encode())
        inputs = [libc_path, busybox_path]
        if self._has_suite("gfxbench4"):
            inputs.extend(
                [
                    self.artifacts[_TARGET_GFXBENCH4_LINUX],
                    self.artifacts[_TARGET_GFXBENCH4_DATA_TAR],
                ]
            )
        if self._has_suite("gfxbench5"):
            inputs.extend(
                [
                    self.artifacts[_TARGET_GFXBENCH5_LINUX],
                    self.artifacts[_TARGET_GFXBENCH5_DATA_TAR],
                ]
            )
        if self._has_suite("vkmark"):
            inputs.extend(
                [
                    self.artifacts[_TARGET_VKMARK_LINUX],
                    self.artifacts[_TARGET_OFFSCREEN_LINUX],
                    self.artifacts[_TARGET_VKMARK_DATA_TAR],
                ]
            )
        for p in inputs:
            h.update(f"{os.path.basename(p)}:{file_stamp(p)}\n".encode())
        return h.hexdigest()[:16]

    def _build_image_tar(self, b: TarArchiveBuilder) -> None:
        extra_dirs = (
            "usr",
            "usr/lib",
            "usr/lib/vkmark",
            "usr/share",
            "usr/share/gfxbench4",
            "usr/share/gfxbench5",
            "usr/share/vkmark",
        )
        b.add_glibc_and_busybox(self.ctx, extra_dirs, ("sh", "sleep", "rm", "cat", "ls"))
        if self._has_suite("gfxbench4"):
            b.add_file("bin/gfxbench4", self.artifacts[_TARGET_GFXBENCH4_LINUX])
            b.add_tar_reg_files(self.artifacts[_TARGET_GFXBENCH4_DATA_TAR], "usr/share/gfxbench4")
        if self._has_suite("gfxbench5"):
            b.add_file("bin/gfxbench5", self.artifacts[_TARGET_GFXBENCH5_LINUX])
            b.add_tar_reg_files(self.artifacts[_TARGET_GFXBENCH5_DATA_TAR], "usr/share/gfxbench5")
        if self._has_suite("vkmark"):
            b.add_file("bin/vkmark", self.artifacts[_TARGET_VKMARK_LINUX])
            b.add_file("usr/lib/vkmark/offscreen.so", self.artifacts[_TARGET_OFFSCREEN_LINUX])
            b.add_tar_reg_files(self.artifacts[_TARGET_VKMARK_DATA_TAR], "usr/share/vkmark")

    def _import_image(self) -> None:
        assert self.docker is not None
        libc_path, busybox_path = resolve_glibc_and_busybox(self.ctx)
        digest = self._image_content_digest(libc_path, busybox_path)
        try:
            if self.docker.image_label(GPUBENCH_IMAGE_REF, GPUBENCH_DIGEST_LABEL) == digest:
                print(
                    f"gpubench: reusing cached image {GPUBENCH_IMAGE_REF} (digest={digest})",
                    file=sys.stderr,
                )
                return
        except Exception:
            pass
        fd, tmp_path = tempfile.mkstemp(prefix="rosetta-gpubench-", suffix=".tar")
        os.close(fd)
        try:
            write_tar_file(tmp_path, 0, 0, self._build_image_tar)
            print(
                f"gpubench: importing container image {GPUBENCH_IMAGE_REF} (digest={digest})...",
                file=sys.stderr,
            )
            self.docker.import_image_file(
                GPUBENCH_IMAGE_REPO,
                GPUBENCH_IMAGE_TAG,
                tmp_path,
                labels={GPUBENCH_DIGEST_LABEL: digest},
                timeout=600.0,
            )
        finally:
            if os.path.exists(tmp_path):
                os.remove(tmp_path)

    def _exec_side(
        self,
        side: str,
        argv: Sequence[str],
        timeout_sec: float,
        log_name: str,
    ) -> tuple[str, str]:
        assert self.ws is not None and self.docker is not None
        if side == "native":
            full = self.ctx.taskset(["env", f"LD_LIBRARY_PATH={self.ws.dir}", *argv])
            res = subprocess.run(
                self.ws.adb.argv("shell", shell_quote(full)),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=timeout_sec,
                check=False,
            )
            stdout = res.stdout.decode("utf-8", errors="replace")
            stderr = res.stderr.decode("utf-8", errors="replace")
            if res.returncode != 0:
                raise RuntimeError(f"exit {res.returncode}\nstdout:\n{stdout}\nstderr:\n{stderr}")
        else:
            env = [
                "LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib:/mnt/asl/opt/graphics/lib/private:"
                "/mnt/asl/opt/graphics/lib/xta64"
            ]
            stdout, stderr, code = self.docker.run_container(
                GPUBENCH_IMAGE_REF,
                argv,
                labels={"dev.asl.display": "true"},
                env=env,
                timeout=timeout_sec,
            )
            if code != 0:
                raise RuntimeError(f"container exit {code}\nstdout:\n{stdout}\nstderr:\n{stderr}")
        combined = stdout + (f"\n--- stderr ---\n{stderr}" if stderr.strip() else "")
        Path(self.ctx.report, log_name).write_text(combined, encoding="utf-8")
        return stdout, stderr

    def _run_gfxbench_round(self, suite: str, side: str, round_idx: int) -> MarkRunResult:
        assert self.ws is not None
        tex_type = resolve_gfxbench_texture_type(suite, self.texture_type)
        is_v5 = suite == "gfxbench5"
        run_res = MarkRunResult(suite=suite, side=side)
        if side == "native":
            binary = self.ws.path(suite)
            data_dir = GFXBENCH5_NATIVE_DATA_DIR if is_v5 else GFXBENCH4_NATIVE_DATA_DIR
            write_dir = self.ws.dir
        else:
            binary = f"/bin/{suite}"
            data_dir = GFXBENCH5_GUEST_DATA_DIR if is_v5 else GFXBENCH4_GUEST_DATA_DIR
            write_dir = "/tmp"
        default_play = 68 if is_v5 else 65
        play_sec = (self.play_time_ms + 999) // 1000 if self.play_time_ms > 0 else default_play
        timeout = float(max(play_sec * 5, 300) if is_v5 else max(play_sec * 4, 180))
        scene_list = self.scenes5 if is_v5 else self.scenes

        for scene in scene_list:
            print(f"gpubench [{suite}] round {round_idx} {side} {scene}...", file=sys.stderr)
            argv = [
                binary,
                "--test",
                scene,
                "--config-dir",
                f"{data_dir}/config",
                "--data-dir",
                data_dir,
                "--write-dir",
                write_dir,
                "--texture-type",
                tex_type,
            ]
            if self.play_time_ms > 0:
                argv.extend(["--play-time", str(self.play_time_ms)])
            stdout, stderr = self._exec_side(
                side, argv, timeout, f"{suite}-{side}-round{round_idx}-{scene}.log"
            )
            parsed = parse_gfxbench_output(scene, stdout, stderr)
            if is_v5 and (parsed.api == "vulkan" or scene.startswith("vulkan_")):
                if not run_res.vulkan_device:
                    run_res.vulkan_device = parsed.renderer
                    run_res.vulkan_version = parsed.gl_version
            elif not run_res.gl_version:
                run_res.device = parsed.renderer
                run_res.gl_version = parsed.gl_version
            if not run_res.device:
                run_res.device = parsed.renderer
            run_res.scenes.append(
                MarkSceneResult(
                    scene=parsed.test_id,
                    fps=parsed.fps,
                    frames=parsed.frames,
                    elapsed_ms=parsed.elapsed_ms,
                )
            )
            print(
                f"gpubench [{suite}] round {round_idx} {side} {scene} -> "
                f"{parsed.fps:.2f} FPS ({parsed.frames:.0f} frames, "
                f"{parsed.elapsed_ms / 1000.0:.1f}s, {parsed.renderer})",
                file=sys.stderr,
            )
        return run_res

    def _run_vkmark_one(self, side: str, round_idx: int) -> MarkRunResult:
        assert self.ws is not None
        print(
            f"gpubench [vkmark] round {round_idx} {side} "
            f"(size={self.size}, duration={self.duration}s)...",
            file=sys.stderr,
        )
        if side == "native":
            binary, data_dir, ws_dir = (
                self.ws.path("vkmark"),
                self.ws.path("vkmark-data"),
                self.ws.path("ws"),
            )
        else:
            binary, data_dir, ws_dir = "/bin/vkmark", "/usr/share/vkmark", "/usr/lib/vkmark"
        argv = [
            binary,
            "--winsys-dir",
            ws_dir,
            "--winsys",
            "offscreen",
            "--data-dir",
            data_dir,
            "--size",
            self.size,
        ]
        if self.duration != 10:
            argv.extend(["-b", f":duration={self.duration}.0"])
            for bench in VKMARK_DEFAULT_BENCHMARKS:
                argv.extend(["-b", bench])
        timeout = float(max(self.duration * 45, 180))
        stdout, stderr = self._exec_side(side, argv, timeout, f"vkmark-{side}-round{round_idx}.log")
        res = parse_vkmark_output(side, stdout, stderr)
        print(
            f"gpubench [vkmark] round {round_idx} {side} -> Score {res.score} "
            f"({len(res.scenes)} scenes, {res.device})",
            file=sys.stderr,
        )
        return res

    def execute(self) -> None:
        self._build_artifacts()
        with DeviceWorkspace.open(self.ctx) as ws:
            self.ws = ws
            self._prepare_device()
            with DockerClient.connect(
                self.ctx.serial, adb_bin=resolve_adb_bin(self.ctx.root)
            ) as docker:
                self.docker = docker
                self._import_image()
                suites = (
                    ["gfxbench4", "gfxbench5", "vkmark"] if self.suite == "all" else [self.suite]
                )
                all_results: dict[str, dict[str, list[MarkRunResult]]] = {}
                sections: list[str] = []
                for s in suites:
                    suite_res: dict[str, list[MarkRunResult]] = {"native": [], "guest": []}
                    all_results[s] = suite_res

                    def _step(round_idx: int, _item: str, side: str, cur_suite: str = s) -> None:
                        if cur_suite in ("gfxbench4", "gfxbench5"):
                            res = self._run_gfxbench_round(cur_suite, side, round_idx)
                        else:
                            res = self._run_vkmark_one(side, round_idx)
                        all_results[cur_suite][side].append(res)

                    run_benchmark_rounds(self.rounds, (), ("native", "guest"), _step)
                    sections.append(summarize_gpubench(s, suite_res["native"], suite_res["guest"]))
        serialized = {
            s: {side: [r.to_json() for r in runs] for side, runs in sides.items()}
            for s, sides in all_results.items()
        }
        write_json(os.path.join(self.ctx.report, "results.json"), serialized)
        summary = "\n\n".join(sections)
        print(summary)
        Path(self.ctx.report, "summary.txt").write_text(summary + "\n", encoding="utf-8")


def run_gpubench(
    ctx: DeviceContext,
    *,
    suite: str,
    scenes_raw: str,
    scenes5_raw: str,
    play_time_ms: int,
    texture_type: str,
    size: str,
    duration: int,
    rounds: int,
) -> None:
    if suite not in ("all", "gfxbench4", "gfxbench5", "vkmark"):
        raise ValueError("--suite must be all, gfxbench4, gfxbench5, or vkmark")
    scenes = parse_gfxbench4_scenes(scenes_raw)
    scenes5 = parse_gfxbench5_scenes(scenes5_raw)
    validate_gfxbench_options(suite, play_time_ms, texture_type)
    if duration < 1 or rounds < 1:
        raise ValueError("--duration and --rounds must be >= 1")
    GPUBenchRunner(
        ctx=ctx,
        suite=suite,
        scenes=scenes,
        scenes5=scenes5,
        play_time_ms=play_time_ms,
        texture_type=texture_type,
        size=size,
        duration=duration,
        rounds=rounds,
    ).execute()
