"""GPU benchmark result models, vkmark output parser, and Markdown summary rendering."""

from __future__ import annotations

import math
import re
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

from ..core.stats import calc_median, render_markdown_table

_MARK_SCENE_RE = re.compile(r"^\s*(\[[^\]]+\]\s*.+?):\s+FPS:\s+(\d+)\s+FrameTime:\s+([0-9.]+)\s+ms")
_MARK_SCORE_RE = re.compile(r"vkmark\s+Score:\s+(\d+)")
_VK_DEVICE_RE = re.compile(r"Device Name:\s+(.+)")


@dataclass
class MarkSceneResult:
    scene: str
    fps: float
    frame_time_ms: float = 0.0
    frames: float = 0.0
    elapsed_ms: float = 0.0

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {"scene": self.scene, "fps": self.fps}
        if self.frame_time_ms:
            out["frame_time_ms"] = self.frame_time_ms
        if self.frames:
            out["frames"] = self.frames
        if self.elapsed_ms:
            out["elapsed_ms"] = self.elapsed_ms
        return out


@dataclass
class MarkRunResult:
    suite: str
    side: str
    device: str = ""
    gl_version: str = ""
    vulkan_device: str = ""
    vulkan_version: str = ""
    score: int = 0
    scenes: list[MarkSceneResult] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)

    def to_json(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "suite": self.suite,
            "side": self.side,
            "device": self.device,
        }
        if self.gl_version:
            out["gl_version"] = self.gl_version
        if self.vulkan_device:
            out["vulkan_device"] = self.vulkan_device
        if self.vulkan_version:
            out["vulkan_version"] = self.vulkan_version
        if self.score:
            out["score"] = self.score
        out["scenes"] = [s.to_json() for s in self.scenes]
        if self.warnings:
            out["warnings"] = list(self.warnings)
        return out


def parse_vkmark_output(side: str, stdout: str, stderr: str) -> MarkRunResult:
    res = MarkRunResult(suite="vkmark", side=side)
    for raw in stdout.splitlines():
        line = raw.strip()
        dev_m = _VK_DEVICE_RE.search(line)
        if dev_m:
            res.device = dev_m.group(1).strip()
        scene_m = _MARK_SCENE_RE.search(line)
        if scene_m:
            res.scenes.append(
                MarkSceneResult(
                    scene=" ".join(scene_m.group(1).split()),
                    fps=float(scene_m.group(2)),
                    frame_time_ms=float(scene_m.group(3)),
                )
            )
        score_m = _MARK_SCORE_RE.search(line)
        if score_m:
            res.score = int(score_m.group(1))
    for raw in stderr.splitlines():
        line = raw.strip()
        if line.startswith(("Warning:", "Error:")):
            res.warnings.append(line)
    if res.score == 0 or not res.scenes:
        raise ValueError(f"incomplete vkmark output (score={res.score}, scenes={len(res.scenes)})")
    return res


def _format_device_header(suite: str, nat: MarkRunResult, gst: MarkRunResult) -> list[str]:
    lines: list[str] = []
    if suite == "gfxbench5":
        if nat.gl_version or gst.gl_version:
            lines.append(f"- Native GLES: `{nat.device}` (`{nat.gl_version}`)")
            lines.append(f"- Guest GLES: `{gst.device}` (`{gst.gl_version}`)")
        if nat.vulkan_device or gst.vulkan_device:
            lines.append(f"- Native Vulkan: `{nat.vulkan_device}` (`{nat.vulkan_version}`)")
            lines.append(f"- Guest Vulkan: `{gst.vulkan_device}` (`{gst.vulkan_version}`)")
    else:
        lines.append(f"- Native device: `{nat.device}`")
        lines.append(f"- Guest device: `{gst.device}`")
    if gst.warnings:
        lines.append(f"- Guest warnings: `{'; '.join(gst.warnings)}`")
    return lines


def _format_gfxbench5_api_table(
    native_by_scene: Mapping[str, Sequence[float]],
    guest_by_scene: Mapping[str, Sequence[float]],
) -> str:
    rows: list[list[str]] = []
    for tier, gl_id, vk_id in (
        ("Normal (1080p)", "gl_5_normal_off", "vulkan_5_normal_off"),
        ("High (1440p)", "gl_5_high_off", "vulkan_5_high_off"),
    ):
        ng = calc_median(native_by_scene.get(gl_id, ()))
        nv = calc_median(native_by_scene.get(vk_id, ()))
        gg = calc_median(guest_by_scene.get(gl_id, ()))
        gv = calc_median(guest_by_scene.get(vk_id, ()))
        if ng <= 0 or nv <= 0 or gg <= 0 or gv <= 0:
            continue
        rows.append(
            [
                tier,
                f"{nv:.2f} / {ng:.2f} (**{nv * 100.0 / ng:.1f}%**)",
                f"{gv:.2f} / {gg:.2f} (**{gv * 100.0 / gg:.1f}%**)",
            ]
        )
    if not rows:
        return ""
    table = render_markdown_table(
        ["Tier", "Native VK / ES 3.2", "Guest VK / ES 3.2"],
        rows,
        colalign=("left", "right", "right"),
    )
    return f"\n\n### Vulkan / OpenGL ES 3.2 (same Aztec Ruins scene)\n\n{table}"


def summarize_gpubench(
    suite: str,
    native_runs: Sequence[MarkRunResult],
    guest_runs: Sequence[MarkRunResult],
) -> str:
    parts = [f"## {suite} (native vs guest, {len(native_runs)} round(s) median)"]
    if native_runs and guest_runs:
        header_lines = _format_device_header(suite, native_runs[0], guest_runs[0])
        if header_lines:
            parts.append("\n".join(header_lines))

    scene_order: list[str] = []
    native_by_scene: dict[str, list[float]] = {}
    guest_by_scene: dict[str, list[float]] = {}
    for run in native_runs:
        for s in run.scenes:
            if s.scene not in native_by_scene:
                scene_order.append(s.scene)
                native_by_scene[s.scene] = []
            native_by_scene[s.scene].append(s.fps)
    for run in guest_runs:
        for s in run.scenes:
            guest_by_scene.setdefault(s.scene, []).append(s.fps)

    log_sum = 0.0
    ratio_count = 0
    rows: list[list[str]] = []
    for name in scene_order:
        n = calc_median(native_by_scene.get(name, ()))
        g = calc_median(guest_by_scene.get(name, ()))
        pct = "-"
        if n > 0 and g > 0:
            pct = f"{g * 100.0 / n:.1f}%"
            log_sum += math.log(g / n)
            ratio_count += 1
        n_str = f"{n:.0f}" if suite == "vkmark" else f"{n:.2f}"
        g_str = f"{g:.0f}" if suite == "vkmark" else f"{g:.2f}"
        rows.append([f"`{name}`", n_str, g_str, pct])

    if suite == "vkmark":
        nm = round(calc_median([float(r.score) for r in native_runs]))
        gm = round(calc_median([float(r.score) for r in guest_runs]))
        pct = f"{gm * 100.0 / nm:.1f}%" if nm > 0 else "-"
        rows.append(["**vkmark Score**", f"**{nm:.0f}**", f"**{gm:.0f}**", f"**{pct}**"])
    elif ratio_count > 0:
        geo = math.exp(log_sum / ratio_count) * 100.0
        rows.append(["**Geometric Mean**", "-", "-", f"**{geo:.1f}%**"])

    table = render_markdown_table(
        ["Scene", "Native FPS", "Guest FPS", "Guest / Native"],
        rows,
        colalign=("left", "right", "right", "right"),
    )
    body = "\n\n".join([*parts, table])
    if suite == "gfxbench5":
        body += _format_gfxbench5_api_table(native_by_scene, guest_by_scene)
    return body
