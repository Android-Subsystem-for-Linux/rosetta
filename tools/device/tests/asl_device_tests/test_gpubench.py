"""Tests for GPU benchmark (GFXBench 4.0, GFXBench 5.0, vkmark) parsers and summaries."""

from __future__ import annotations

import re

import pytest

from asl_device.bench.gpu_gfxbench import (
    GFXBENCH4_DEFAULT_SCENES,
    GFXBENCH5_DEFAULT_SCENES,
    parse_gfxbench_output,
    resolve_gfxbench_texture_type,
    validate_gfxbench_options,
)
from asl_device.bench.gpu_report import (
    MarkRunResult,
    MarkSceneResult,
    parse_vkmark_output,
    summarize_gpubench,
)
from asl_device.cli_types import CsvChoice


def _norm_ws(text: str) -> str:
    return "\n".join(re.sub(r" +", " ", line) for line in text.splitlines())


def test_parse_gfxbench4_and_summary() -> None:
    nat_manh = parse_gfxbench_output(
        "gl_manhattan_off",
        '{"elapsed_ms":60120,"fps":82.4,"frames":4954,"gl_version":"OpenGL ES 3.2","renderer":"Adreno 619","score":4954,"status":"OK","test_id":"gl_manhattan_off","unit":"frames"}',
        "",
    )
    gst_manh = parse_gfxbench_output(
        "gl_manhattan_off",
        '{"elapsed_ms":60080,"fps":74.16,"frames":4456,"gl_version":"OpenGL ES 3.1","renderer":"Adreno 619","score":4456,"status":"OK","test_id":"gl_manhattan_off","unit":"frames"}',
        "",
    )
    nat = MarkRunResult(
        suite="gfxbench4",
        side="native",
        device=nat_manh.renderer,
        scenes=[
            MarkSceneResult(scene=nat_manh.test_id, fps=nat_manh.fps),
            MarkSceneResult(scene="gl_alu2_off", fps=120.0),
        ],
    )
    gst = MarkRunResult(
        suite="gfxbench4",
        side="guest",
        device=gst_manh.renderer,
        scenes=[
            MarkSceneResult(scene=gst_manh.test_id, fps=gst_manh.fps),
            MarkSceneResult(scene="gl_alu2_off", fps=114.0),
        ],
    )
    md = _norm_ws(summarize_gpubench("gfxbench4", [nat], [gst]))
    for expected in (
        "| `gl_manhattan_off` | 82.40 | 74.16 | 90.0% |",
        "| `gl_alu2_off` | 120.00 | 114.00 | 95.0% |",
        "| **Geometric Mean** | - | - | **92.5%** |",
    ):
        assert expected in md

    for bad in (
        "",
        "{broken}",
        '{"test_id":"gl_alu2_off","status":"OK","fps":10}',
        '{"test_id":"gl_manhattan_off","status":"FAILED","fps":0}',
    ):
        with pytest.raises(ValueError):
            parse_gfxbench_output("gl_manhattan_off", bad, "")


def test_parse_gfxbench5_and_summary() -> None:
    nat_gl = parse_gfxbench_output(
        "gl_5_normal_off",
        '{"api":"gles","elapsed_ms":64300,"fps":20.0,"frames":1286,"gl_version":"OpenGL ES 3.2","renderer":"Adreno 619","score":1286,"status":"OK","test_id":"gl_5_normal_off","unit":"frames"}',
        "",
    )
    assert nat_gl.api == "gles"
    gst_vk = parse_gfxbench_output(
        "vulkan_5_normal_off",
        '{"api":"vulkan","elapsed_ms":64300,"fps":22.0,"frames":1414,"gl_version":"0x403000 0x1","renderer":"0x6010901 - Virtio-GPU GFXStream","score":1414,"status":"OK","test_id":"vulkan_5_normal_off","unit":"frames"}',
        "",
    )
    assert gst_vk.api == "vulkan"
    nat = MarkRunResult(
        suite="gfxbench5",
        side="native",
        device=nat_gl.renderer,
        gl_version=nat_gl.gl_version,
        vulkan_device="0x6010901 - Adreno (TM) 619",
        vulkan_version="0x403000 0x1",
        scenes=[
            MarkSceneResult(scene="gl_5_normal_off", fps=20.0),
            MarkSceneResult(scene="vulkan_5_normal_off", fps=25.0),
        ],
    )
    gst = MarkRunResult(
        suite="gfxbench5",
        side="guest",
        device="Adreno 619 (gfxstream)",
        gl_version="OpenGL ES 3.2",
        vulkan_device=gst_vk.renderer,
        vulkan_version=gst_vk.gl_version,
        scenes=[
            MarkSceneResult(scene="gl_5_normal_off", fps=18.0),
            MarkSceneResult(scene="vulkan_5_normal_off", fps=22.0),
        ],
    )
    md = _norm_ws(summarize_gpubench("gfxbench5", [nat], [gst]))
    for expected in (
        "- Native GLES: `Adreno 619` (`OpenGL ES 3.2`)",
        "- Guest Vulkan: `0x6010901 - Virtio-GPU GFXStream` (`0x403000 0x1`)",
        "| `gl_5_normal_off` | 20.00 | 18.00 | 90.0% |",
        "| `vulkan_5_normal_off` | 25.00 | 22.00 | 88.0% |",
        "| **Geometric Mean** | - | - | **89.0%** |",
        "| Normal (1080p) | 25.00 / 20.00 (**125.0%**) | 22.00 / 18.00 (**122.2%**) |",
    ):
        assert expected in md


def test_gfxbench_options_validation() -> None:
    scenes4 = CsvChoice(GFXBENCH4_DEFAULT_SCENES, label="GFXBench 4.0 scene")
    scenes5 = CsvChoice(GFXBENCH5_DEFAULT_SCENES, label="GFXBench 5.0 scene")
    assert scenes4.parse("gl_manhattan_off, gl_alu2_off, gl_manhattan_off") == [
        "gl_manhattan_off",
        "gl_alu2_off",
    ]
    with pytest.raises(ValueError):
        scenes4.parse("gl_4_off")
    assert scenes5.parse("gl_5_normal_off, vulkan_5_high_off, gl_5_normal_off") == [
        "gl_5_normal_off",
        "vulkan_5_high_off",
    ]
    with pytest.raises(ValueError):
        scenes5.parse("gl_manhattan_off")

    assert resolve_gfxbench_texture_type("gfxbench4", "Auto") == "ETC2"
    assert resolve_gfxbench_texture_type("gfxbench5", "Auto") == "ASTC"

    for suite, tex, play_ms, want_err in (
        ("all", "Auto", 0, False),
        ("gfxbench4", "ETC2", 10000, False),
        ("gfxbench5", "ASTC", 10000, False),
        ("vkmark", "ASTC", 0, False),
        ("all", "ETC2", 0, True),
        ("all", "ASTC", 0, True),
        ("gfxbench4", "ASTC", 0, True),
        ("gfxbench5", "ETC2", 0, True),
        ("gfxbench5", "DXT1", 0, True),
        ("gfxbench4", "Auto", 500, True),
    ):
        if want_err:
            with pytest.raises(ValueError):
                validate_gfxbench_options(suite, play_ms, tex)
        else:
            validate_gfxbench_options(suite, play_ms, tex)


def test_parse_vkmark_output_and_summary() -> None:
    native_out = (
        "    Device Name:    Adreno (TM) 619\n"
        "[vertex] device-local=true: FPS: 5415 FrameTime: 0.185 ms\n"
        "[shading] shading=phong: FPS: 2833 FrameTime: 0.353 ms\n"
        "[cube] <default>: FPS: 7379 FrameTime: 0.136 ms\n"
        "                                   vkmark Score: 5209\n"
    )
    guest_out = (
        "    Device Name:    Virtio-GPU GFXStream (Adreno (TM) 619)\n"
        "[vertex] device-local=true: FPS: 3421 FrameTime: 0.292 ms\n"
        "[shading] shading=phong: FPS: 2682 FrameTime: 0.373 ms\n"
        "[cube] <default>: FPS: 3017 FrameTime: 0.331 ms\n"
        "                                   vkmark Score: 3040\n"
    )
    nat = parse_vkmark_output("native", native_out, "")
    gst = parse_vkmark_output("guest", guest_out, "")
    md = _norm_ws(summarize_gpubench("vkmark", [nat], [gst]))
    assert "**vkmark Score** | **5209** | **3040** | **58.4%**" in md
    assert "94.7%" in md
    with pytest.raises(ValueError, match="incomplete vkmark output"):
        parse_vkmark_output("guest", "empty output", "")
