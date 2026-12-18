"""GFXBench 4.0 and GFXBench 5.0 scene parsing, validation, output parsing, and cache helpers."""

from __future__ import annotations

import json
from dataclasses import dataclass

GPUBENCH_PERSISTENT_DIR = "/data/local/tmp/rosetta-gpubench"
GFXBENCH4_NATIVE_DATA_DIR = f"{GPUBENCH_PERSISTENT_DIR}/gfxbench4-data"
GFXBENCH4_GUEST_DATA_DIR = "/usr/share/gfxbench4"
GFXBENCH5_NATIVE_DATA_DIR = f"{GPUBENCH_PERSISTENT_DIR}/gfxbench5-data"
GFXBENCH5_GUEST_DATA_DIR = "/usr/share/gfxbench5"
GPUBENCH_DIGEST_LABEL = "dev.asl.gpubench.digest"

GFXBENCH4_DEFAULT_SCENES: tuple[str, ...] = (
    "gl_manhattan_off",
    "gl_manhattan31_off",
    "gl_driver2_off",
    "gl_alu2_off",
    "gl_fill2_off",
)

GFXBENCH5_DEFAULT_SCENES: tuple[str, ...] = (
    "gl_5_normal_off",
    "gl_5_high_off",
    "vulkan_5_normal_off",
    "vulkan_5_high_off",
)


@dataclass(frozen=True)
class GfxbenchSceneResult:
    test_id: str
    api: str
    fps: float
    frames: float
    score: float
    unit: str
    elapsed_ms: float
    renderer: str
    gl_version: str
    status: str
    error: str = ""


def _parse_scenes(raw: str, allowed: tuple[str, ...], label: str, flag: str) -> list[str]:
    scenes: list[str] = []
    for part in raw.split(","):
        name = part.strip()
        if not name:
            continue
        if name not in allowed:
            raise ValueError(f"unknown {label} scene {name!r} (allowed: {','.join(allowed)})")
        if name not in scenes:
            scenes.append(name)
    if not scenes:
        raise ValueError(f"{flag} must specify at least one {label} test ID")
    return scenes


def parse_gfxbench4_scenes(raw: str) -> list[str]:
    return _parse_scenes(raw, GFXBENCH4_DEFAULT_SCENES, "GFXBench 4.0", "--scenes")


def parse_gfxbench5_scenes(raw: str) -> list[str]:
    return _parse_scenes(raw, GFXBENCH5_DEFAULT_SCENES, "GFXBench 5.0", "--scenes5")


def resolve_gfxbench_texture_type(suite: str, texture_type: str) -> str:
    if texture_type not in ("Auto", "ETC2", "ASTC"):
        raise ValueError(f"--texture-type must be Auto, ETC2, or ASTC, got {texture_type!r}")
    if suite == "gfxbench4":
        if texture_type in ("Auto", "ETC2"):
            return "ETC2"
        raise ValueError(
            f"gfxbench4 data pack only includes ETC2 textures (got --texture-type {texture_type})"
        )
    if suite == "gfxbench5":
        if texture_type in ("Auto", "ASTC"):
            return "ASTC"
        raise ValueError(
            f"gfxbench5 data pack only includes ASTC textures (got --texture-type {texture_type})"
        )
    raise ValueError(f"unsupported gfxbench suite {suite!r}")


def validate_gfxbench_options(suite: str, play_time_ms: int, texture_type: str) -> None:
    if play_time_ms < 0 or (0 < play_time_ms < 1000):
        raise ValueError(
            f"--play-time must be 0 (official config) or >= 1000 ms, got {play_time_ms}"
        )
    if texture_type not in ("Auto", "ETC2", "ASTC"):
        raise ValueError(f"--texture-type must be Auto, ETC2, or ASTC, got {texture_type!r}")
    for candidate in ("gfxbench4", "gfxbench5"):
        if suite in ("all", candidate):
            resolve_gfxbench_texture_type(candidate, texture_type)


def parse_gfxbench_output(expected_scene: str, stdout: str, stderr: str) -> GfxbenchSceneResult:
    json_line = ""
    for raw in stdout.splitlines():
        trimmed = raw.strip()
        if trimmed.startswith("{") and trimmed.endswith("}"):
            json_line = trimmed
    if not json_line:
        raise ValueError(f"no JSON result for {expected_scene} (stderr: {stderr.strip()})")
    try:
        data = json.loads(json_line)
    except json.JSONDecodeError as exc:
        raise ValueError(f"invalid JSON for {expected_scene}: {exc}") from exc
    res = GfxbenchSceneResult(
        test_id=str(data.get("test_id") or ""),
        api=str(data.get("api") or ""),
        fps=float(data.get("fps", 0.0)),
        frames=float(data.get("frames", 0.0)),
        score=float(data.get("score", 0.0)),
        unit=str(data.get("unit") or ""),
        elapsed_ms=float(data.get("elapsed_ms", 0.0)),
        renderer=str(data.get("renderer") or ""),
        gl_version=str(data.get("gl_version") or ""),
        status=str(data.get("status") or ""),
        error=str(data.get("error") or ""),
    )
    if expected_scene and res.test_id != expected_scene:
        raise ValueError(f"mismatched test_id {res.test_id!r}, want {expected_scene!r}")
    if res.status != "OK" or res.fps <= 0:
        raise ValueError(
            f"test {res.test_id} failed (status={res.status!r} fps={res.fps:.4f} err={res.error!r})"
        )
    return res
