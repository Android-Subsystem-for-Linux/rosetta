"""Graphics benchmark JSONL schema, regression gate audit, SurfaceFlinger & mtrack parsers."""

from __future__ import annotations

import json
import re
import sys
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from ..core.context import DeviceContext
from ..core.stats import render_markdown_table

GRAPHICS_DEFAULT_CTX = 48
GFX_MAX_FPS_DROP_RATIO = 0.20
GFX_MAX_P95_INCREASE_RATIO = 0.30
GFX_P95_NOISE_FLOOR_MS = 1.0
GFX_MAX_MTRACK_LEAK_KIB = 4096

GFX_CASE_ORDER: tuple[str, ...] = (
    "context_capacity",
    "cross_group_image",
    "concurrent_pipe_latency",
    "compressed_textures",
    "desktop_gl_mobileglues",
    "persistent_buffer_storage",
    "kms_scanout_xrgb8888",
    "kms_scanout_abgr8888",
    "egl_mtrack_leak",
)

_ASL_LAYER_RE = re.compile(r"AslLayer-\d+")
_ASL_FALLBACK_RE = re.compile(r"AslFallback")
_EGL_MTRACK_RE = re.compile(r"EGL mtrack\s+(\d+)")


@dataclass
class GfxRecord:
    suite: str = "gfx"
    case: str = ""
    ok: bool = False
    checksum: int = 0
    fps: float = 0.0
    p50_ms: float = 0.0
    p95_ms: float = 0.0
    p99_ms: float = 0.0
    max_ms: float = 0.0
    gl_errors: int = 0
    live_contexts: int = 0
    target_contexts: int = 0
    gbm_checksum: int = 0
    sf_asl_layer: int | None = None
    sf_asl_fallback: int | None = None
    mtrack_before_kib: int | None = None
    mtrack_after_kib: int | None = None
    mtrack_delta_kib: int | None = None
    error: str = ""

    @classmethod
    def from_json(cls, data: Mapping[str, Any]) -> GfxRecord:
        def _opt_int(key: str) -> int | None:
            val = data.get(key)
            return int(val) if val is not None else None

        return cls(
            suite=str(data.get("suite") or ""),
            case=str(data.get("case") or ""),
            ok=bool(data.get("ok", False)),
            checksum=int(data.get("checksum", 0)),
            fps=float(data.get("fps", 0.0)),
            p50_ms=float(data.get("p50_ms", 0.0)),
            p95_ms=float(data.get("p95_ms", 0.0)),
            p99_ms=float(data.get("p99_ms", 0.0)),
            max_ms=float(data.get("max_ms", 0.0)),
            gl_errors=int(data.get("gl_errors", 0)),
            live_contexts=int(data.get("live_contexts", 0)),
            target_contexts=int(data.get("target_contexts", 0)),
            gbm_checksum=int(data.get("gbm_checksum", 0)),
            sf_asl_layer=_opt_int("sf_asl_layer"),
            sf_asl_fallback=_opt_int("sf_asl_fallback"),
            mtrack_before_kib=_opt_int("mtrack_before_kib"),
            mtrack_after_kib=_opt_int("mtrack_after_kib"),
            mtrack_delta_kib=_opt_int("mtrack_delta_kib"),
            error=str(data.get("error") or ""),
        )

    def to_json(self) -> dict[str, Any]:
        return {
            "suite": self.suite,
            "case": self.case,
            "ok": self.ok,
            "checksum": self.checksum,
            "fps": self.fps,
            "p50_ms": self.p50_ms,
            "p95_ms": self.p95_ms,
            "p99_ms": self.p99_ms,
            "max_ms": self.max_ms,
            "gl_errors": self.gl_errors,
            "live_contexts": self.live_contexts,
            "target_contexts": self.target_contexts,
            "gbm_checksum": self.gbm_checksum,
            "sf_asl_layer": self.sf_asl_layer,
            "sf_asl_fallback": self.sf_asl_fallback,
            "mtrack_before_kib": self.mtrack_before_kib,
            "mtrack_after_kib": self.mtrack_after_kib,
            "mtrack_delta_kib": self.mtrack_delta_kib,
            "error": self.error,
        }


@dataclass(frozen=True)
class DesktopAuditReport:
    desktop: str
    sf_asl_layer: int
    sf_asl_fallback: int
    egl_bad_alloc_hits: int
    offscreen_no_fbo_hits: int
    gl_error_0x500_hits: int
    top_snippet: list[str]

    def to_json(self) -> dict[str, Any]:
        return {
            "desktop": self.desktop,
            "sf_asl_layer": self.sf_asl_layer,
            "sf_asl_fallback": self.sf_asl_fallback,
            "egl_bad_alloc_hits": self.egl_bad_alloc_hits,
            "offscreen_no_fbo_hits": self.offscreen_no_fbo_hits,
            "gl_error_0x500_hits": self.gl_error_0x500_hits,
            "top_snippet": list(self.top_snippet),
        }

    def summary(self) -> str:
        return (
            f"- SurfaceFlinger: AslLayer={self.sf_asl_layer}, AslFallback={self.sf_asl_fallback}\n"
            f"- Logcat anomalies: EGL_BAD_ALLOC={self.egl_bad_alloc_hits}, "
            f"OffscreenQuickView={self.offscreen_no_fbo_hits}, "
            f"GL_error_0x500={self.gl_error_0x500_hits}\n"
        )


def read_gfx_jsonl(path: str) -> dict[str, GfxRecord]:
    records: dict[str, GfxRecord] = {}
    with open(path, encoding="utf-8") as fh:
        for line_no, raw in enumerate(fh, start=1):
            line = raw.strip()
            if not line.startswith("{") or '"suite":"gfx"' not in line:
                continue
            try:
                parsed = json.loads(line)
            except json.JSONDecodeError as exc:
                raise ValueError(f"{path}:{line_no}: corrupt gfx JSONL: {exc}") from exc
            rec = GfxRecord.from_json(parsed)
            if rec.suite != "gfx":
                continue
            if not rec.case:
                raise ValueError(f"{path}:{line_no}: missing case field")
            records[rec.case] = rec
    if not records:
        raise ValueError(f"{path}: contains no gfx benchmark records")
    return records


def _ordered_cases(a: Mapping[str, GfxRecord], b: Mapping[str, GfxRecord]) -> list[str]:
    out = [c for c in GFX_CASE_ORDER if c in a or c in b]
    seen = set(out)
    extras = sorted({*a.keys(), *b.keys()} - seen)
    return [*out, *extras]


def _audit_candidate_record(
    name: str,
    base: GfxRecord | None,
    cand: GfxRecord,
) -> list[str]:
    fails: list[str] = []
    if not cand.ok:
        fails.append(f"{name}: candidate failed (gl_errors={cand.gl_errors}, error={cand.error!r})")
    if cand.gl_errors > 0:
        fails.append(f"{name}: gl_errors={cand.gl_errors} (must be 0)")
    if name == "context_capacity":
        target = cand.target_contexts or GRAPHICS_DEFAULT_CTX
        if cand.live_contexts < target:
            fails.append(f"{name}: live_contexts={cand.live_contexts} < target={target}")
    if name.startswith("kms_scanout_"):
        if cand.sf_asl_layer is None or cand.sf_asl_fallback is None:
            fails.append(f"{name}: missing SurfaceFlinger layer audit fields")
        elif cand.sf_asl_layer == 0 and cand.sf_asl_fallback == 0:
            fails.append(f"{name}: surface_not_attached (AslLayer=0, AslFallback=0)")
        elif cand.sf_asl_layer == 0 or cand.sf_asl_fallback > 0:
            fails.append(
                f"{name}: expected Tier 1 scanout "
                f"(AslLayer={cand.sf_asl_layer}, AslFallback={cand.sf_asl_fallback})"
            )
    if name == "egl_mtrack_leak":
        if cand.mtrack_delta_kib is None:
            fails.append(f"{name}: missing mtrack_delta_kib audit field")
        elif cand.mtrack_delta_kib > GFX_MAX_MTRACK_LEAK_KIB:
            fails.append(
                f"{name}: EGL mtrack leaked +{cand.mtrack_delta_kib} KiB "
                f"(limit {GFX_MAX_MTRACK_LEAK_KIB} KiB)"
            )
    if base is not None and base.ok and cand.ok:
        if base.checksum != 0 and cand.checksum != base.checksum:
            fails.append(f"{name}: checksum mismatch (base={base.checksum}, cand={cand.checksum})")
        if base.gbm_checksum != 0 and cand.gbm_checksum != base.gbm_checksum:
            fails.append(
                f"{name}: gbm_checksum mismatch (base={base.gbm_checksum}, cand={cand.gbm_checksum})"
            )
        if base.fps > 0 and cand.fps < base.fps * (1.0 - GFX_MAX_FPS_DROP_RATIO):
            fails.append(
                f"{name}: FPS regressed {base.fps:.2f} -> {cand.fps:.2f} "
                f"(>{GFX_MAX_FPS_DROP_RATIO * 100:.0f}% drop)"
            )
        if (
            base.p95_ms > 0
            and cand.p95_ms > base.p95_ms * (1.0 + GFX_MAX_P95_INCREASE_RATIO)
            and cand.p95_ms - base.p95_ms > GFX_P95_NOISE_FLOOR_MS
        ):
            fails.append(
                f"{name}: p95 latency regressed {base.p95_ms:.2f}ms -> {cand.p95_ms:.2f}ms"
            )
    return fails


def _format_metrics(rec: GfxRecord) -> str:
    if rec.case == "egl_mtrack_leak" and rec.mtrack_delta_kib is not None:
        return f"{rec.mtrack_delta_kib:+d} KiB"
    return f"{rec.fps:.1f} / {rec.p95_ms:.2f} / {rec.max_ms:.2f} ms"


def _format_audit_note(rec: GfxRecord) -> str:
    parts: list[str] = []
    if rec.target_contexts > 0:
        parts.append(f"ctx={rec.live_contexts}/{rec.target_contexts}")
    if rec.sf_asl_layer is not None and rec.sf_asl_fallback is not None:
        parts.append(f"Layer={rec.sf_asl_layer} Fallback={rec.sf_asl_fallback}")
    if (
        rec.mtrack_before_kib is not None
        and rec.mtrack_after_kib is not None
        and rec.mtrack_delta_kib is not None
    ):
        parts.append(
            f"mtrack {rec.mtrack_before_kib}->{rec.mtrack_after_kib} ({rec.mtrack_delta_kib:+d} KiB)"
        )
    if rec.error:
        parts.append(rec.error)
    return "; ".join(parts) if parts else "ok"


def compare_graphics(baseline_path: str, candidate_path: str) -> tuple[str, list[str]]:
    base_map = read_gfx_jsonl(baseline_path)
    cand_map = read_gfx_jsonl(candidate_path)
    rows: list[list[str]] = []
    failures: list[str] = []
    for name in _ordered_cases(base_map, cand_map):
        base = base_map.get(name)
        cand = cand_map.get(name)
        if cand is None:
            assert base is not None
            failures.append(f"{name}: missing in candidate")
            rows.append([name, "MISSING", _format_metrics(base), "-", "-", "missing in candidate"])
            continue
        case_fails = _audit_candidate_record(name, base, cand)
        failures.extend(case_fails)
        status = "FAIL" if case_fails else "PASS"
        base_col = "-"
        delta_col = "-"
        if base is not None:
            base_col = _format_metrics(base)
            if base.ok and cand.ok and base.fps > 0 and cand.fps > 0:
                delta_col = f"{cand.fps / base.fps:.2f}x FPS"
            elif not base.ok and cand.ok:
                delta_col = "FIXED"
        rows.append(
            [name, status, base_col, _format_metrics(cand), delta_col, _format_audit_note(cand)]
        )
    table = render_markdown_table(
        ["用例", "状态", "基线 FPS / p95 / max", "候选 FPS / p95 / max", "变化", "审计详情"],
        rows,
        colalign=("left", "left", "right", "right", "right", "left"),
    )
    return table, failures


def summarize_native_vs_guest(native_path: str, guest_path: str) -> str:
    nat_map = read_gfx_jsonl(native_path)
    gst_map = read_gfx_jsonl(guest_path)
    rows: list[list[str]] = []
    for name in _ordered_cases(nat_map, gst_map):
        nat = nat_map.get(name)
        gst = gst_map.get(name)
        nat_col = _format_metrics(nat) if nat is not None else "-"
        if gst is None:
            rows.append([name, nat_col, "-", "MISSING", "-"])
            continue
        gst_col = _format_metrics(gst)
        status = "PASS" if gst.ok and gst.gl_errors == 0 else "FAIL"
        if (
            nat is not None
            and nat.ok
            and gst.ok
            and nat.checksum != 0
            and gst.checksum != nat.checksum
        ):
            status = "CHECKSUM_DIFF"
        rows.append([name, nat_col, gst_col, status, _format_audit_note(gst)])
    return render_markdown_table(
        ["用例", "原生 FPS / p95 / max", "客体 FPS / p95 / max", "客体状态", "审计详情"],
        rows,
        colalign=("left", "right", "right", "left", "left"),
    )


def parse_surfaceflinger_layers(dump: str) -> tuple[int, int]:
    """Count distinct active AslLayer-* and AslFallback entries in dumpsys SurfaceFlinger."""
    has_hwc = "HWC layers:" in dump
    seen_layers: set[str] = set()
    seen_fallbacks: set[str] = set()
    in_hwc = not has_hwc
    for line in dump.splitlines():
        if has_hwc:
            if "HWC layers:" in line:
                in_hwc = True
                continue
            if in_hwc and (
                not line.strip()
                or line.startswith("Planner")
                or line.startswith("h/w composer state:")
            ):
                in_hwc = False
                continue
        if not in_hwc:
            continue
        match = _ASL_LAYER_RE.search(line)
        if match:
            seen_layers.add(match.group(0))
        if _ASL_FALLBACK_RE.search(line):
            seen_fallbacks.add("AslFallback")
    return len(seen_layers), len(seen_fallbacks)


def parse_egl_mtrack_kib(meminfo: str) -> int | None:
    match = _EGL_MTRACK_RE.search(meminfo)
    if match is None:
        return None
    return int(match.group(1), 10)


def extract_gfx_jsonl(raw: str) -> list[str]:
    return [
        trimmed
        for line in raw.splitlines()
        if (trimmed := line.strip()).startswith("{") and '"suite":"gfx"' in trimmed
    ]


def run_graphics_compare(ctx: DeviceContext, baseline: str, candidate: str) -> None:
    table, failures = compare_graphics(ctx.path(baseline), ctx.path(candidate))
    print(table)
    if failures:
        for item in failures:
            print("FAIL:", item, file=sys.stderr)
        raise RuntimeError(f"graphics regression gate failed with {len(failures)} violation(s)")
