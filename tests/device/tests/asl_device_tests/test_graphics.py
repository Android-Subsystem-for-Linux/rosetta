"""Tests for graphics JSONL comparison gates, SurfaceFlinger, and EGL mtrack parsers."""

from __future__ import annotations

from pathlib import Path

from asl_device.bench.graphics_compare import (
    compare_graphics,
    parse_egl_mtrack_kib,
    parse_surfaceflinger_layers,
)


def _write_jsonl(tmp_path: Path, name: str, lines: list[str]) -> str:
    p = tmp_path / name
    p.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return str(p)


def test_compare_graphics_accepts_improvement_and_passes_gate(tmp_path: Path) -> None:
    base = _write_jsonl(
        tmp_path,
        "before.jsonl",
        [
            '{"suite":"gfx","case":"context_capacity","ok":false,"checksum":111,"fps":20.0,"p50_ms":4.0,"p95_ms":6.0,"p99_ms":7.0,"max_ms":8.0,"gl_errors":1,"live_contexts":31,"target_contexts":48,"error":"EGL_BAD_ALLOC"}',
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":777}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":555,"fps":40.0,"p50_ms":10.0,"p95_ms":22.0,"p99_ms":25.0,"max_ms":28.0,"gl_errors":0}',
            '{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":58.0,"p50_ms":16.5,"p95_ms":19.0,"p99_ms":21.0,"max_ms":22.0,"gl_errors":0,"sf_asl_layer":0,"sf_asl_fallback":1}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}',
        ],
    )
    cand = _write_jsonl(
        tmp_path,
        "after.jsonl",
        [
            '{"suite":"gfx","case":"context_capacity","ok":true,"checksum":222,"fps":25.0,"p50_ms":3.5,"p95_ms":5.0,"p99_ms":6.0,"max_ms":6.5,"gl_errors":0,"live_contexts":48,"target_contexts":48}',
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":110.0,"p50_ms":7.0,"p95_ms":9.0,"p99_ms":10.0,"max_ms":11.0,"gl_errors":0,"gbm_checksum":777}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":555,"fps":180.0,"p50_ms":2.0,"p95_ms":3.0,"p99_ms":3.5,"max_ms":4.0,"gl_errors":0}',
            '{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_asl_layer":1,"sf_asl_fallback":0}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}',
        ],
    )
    table, fails = compare_graphics(base, cand)
    assert fails == []
    assert "FIXED" in table


def test_compare_graphics_catches_regressions_and_unattached_surface(tmp_path: Path) -> None:
    base = _write_jsonl(
        tmp_path,
        "before.jsonl",
        [
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":60.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}',
            '{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_asl_layer":1,"sf_asl_fallback":0}',
            '{"suite":"gfx","case":"kms_scanout_abgr8888","ok":true,"checksum":444,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_asl_layer":1,"sf_asl_fallback":0}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}',
        ],
    )
    cand = _write_jsonl(
        tmp_path,
        "after.jsonl",
        [
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":123,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":35.0,"p50_ms":25.0,"p95_ms":30.0,"p99_ms":32.0,"max_ms":35.0,"gl_errors":0}',
            '{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_asl_layer":0,"sf_asl_fallback":0}',
            '{"suite":"gfx","case":"kms_scanout_abgr8888","ok":true,"checksum":444,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_asl_layer":0,"sf_asl_fallback":1}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":92160,"mtrack_delta_kib":81920}',
        ],
    )
    _, fails = compare_graphics(base, cand)
    joined = "\n".join(fails)
    for expected in (
        "checksum mismatch",
        "FPS regressed",
        "p95 latency regressed",
        "surface_not_attached",
        "expected Tier 1 scanout",
        "EGL mtrack leaked",
    ):
        assert expected in joined


def test_parsers_surfaceflinger_and_egl_mtrack() -> None:
    sf = "\n".join(
        [
            "* Layer 0x1 (AslFallback#456)",
            "Display 123 (active) HWC layers:",
            "--------------------------------",
            " AslLayer-0#123",
            "  rel 0 | 1 | 0 | DEVICE | 0 | 0 0 1080 2400",
            "",
            "Planner is disabled",
            "+ Layer (AslFallback#456)",
        ]
    )
    assert parse_surfaceflinger_layers(sf) == (1, 0)
    assert parse_egl_mtrack_kib("  Native Heap 12000\n  EGL mtrack 49152 49152 0\n") == 49152
    assert parse_egl_mtrack_kib("  Native Heap 12000\n") is None


def test_compare_graphics_rejects_zeroed_and_missing_audit_fields(tmp_path: Path) -> None:
    base = _write_jsonl(
        tmp_path,
        "before.jsonl",
        [
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":777}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":60.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}',
        ],
    )
    cand = _write_jsonl(
        tmp_path,
        "after.jsonl",
        [
            '{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":0}',
            '{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":0.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}',
            '{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0}',
        ],
    )
    _, fails = compare_graphics(base, cand)
    joined = "\n".join(fails)
    for expected in ("gbm_checksum mismatch", "FPS regressed", "missing mtrack_delta_kib"):
        assert expected in joined
