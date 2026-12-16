package main

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeTempJSONL(t *testing.T, name, content string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), name)
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestCompareGfxBench_AcceptsImprovementAndPassesGate(t *testing.T) {
	base := writeTempJSONL(t, "before.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"context_capacity","ok":false,"checksum":111,"fps":20.0,"p50_ms":4.0,"p95_ms":6.0,"p99_ms":7.0,"max_ms":8.0,"gl_errors":1,"live_contexts":31,"target_contexts":48,"error":"EGL_BAD_ALLOC"}`,
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":777}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":555,"fps":40.0,"p50_ms":10.0,"p95_ms":22.0,"p99_ms":25.0,"max_ms":28.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":58.0,"p50_ms":16.5,"p95_ms":19.0,"p99_ms":21.0,"max_ms":22.0,"gl_errors":0,"sf_rosetta_layer":0,"sf_rosetta_fallback":1}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}`,
	}, "\n")+"\n")

	cand := writeTempJSONL(t, "after.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"context_capacity","ok":true,"checksum":222,"fps":25.0,"p50_ms":3.5,"p95_ms":5.0,"p99_ms":6.0,"max_ms":6.5,"gl_errors":0,"live_contexts":48,"target_contexts":48}`,
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":110.0,"p50_ms":7.0,"p95_ms":9.0,"p99_ms":10.0,"max_ms":11.0,"gl_errors":0,"gbm_checksum":777}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":555,"fps":180.0,"p50_ms":2.0,"p95_ms":3.0,"p99_ms":3.5,"max_ms":4.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_rosetta_layer":1,"sf_rosetta_fallback":0}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}`,
	}, "\n")+"\n")

	table, fails, err := compareGfxBench(base, cand)
	if err != nil {
		t.Fatalf("compareGfxBench returned error: %v", err)
	}
	if len(fails) != 0 {
		t.Fatalf("expected zero gate failures, got: %v\n%s", fails, table)
	}
	if !strings.Contains(table, "FIXED") {
		t.Fatalf("expected FIXED marker for context_capacity progression:\n%s", table)
	}
}

func TestCompareGfxBench_CatchesRegressionsAndUnattachedSurface(t *testing.T) {
	base := writeTempJSONL(t, "before.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":60.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_rosetta_layer":1,"sf_rosetta_fallback":0}`,
		`{"suite":"gfx","case":"kms_scanout_abgr8888","ok":true,"checksum":444,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_rosetta_layer":1,"sf_rosetta_fallback":0}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}`,
	}, "\n")+"\n")

	cand := writeTempJSONL(t, "after.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":123,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":35.0,"p50_ms":25.0,"p95_ms":30.0,"p99_ms":32.0,"max_ms":35.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"kms_scanout_xrgb8888","ok":true,"checksum":333,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_rosetta_layer":0,"sf_rosetta_fallback":0}`,
		`{"suite":"gfx","case":"kms_scanout_abgr8888","ok":true,"checksum":444,"fps":60.0,"p50_ms":16.6,"p95_ms":17.0,"p99_ms":17.5,"max_ms":18.0,"gl_errors":0,"sf_rosetta_layer":0,"sf_rosetta_fallback":1}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":92160,"mtrack_delta_kib":81920}`,
	}, "\n")+"\n")

	_, fails, err := compareGfxBench(base, cand)
	if err != nil {
		t.Fatalf("compareGfxBench unexpected err: %v", err)
	}
	joined := strings.Join(fails, "\n")
	for _, want := range []string{
		"checksum mismatch",
		"FPS regressed",
		"p95 latency regressed",
		"surface_not_attached",
		"expected Tier 1 scanout",
		"EGL mtrack leaked",
	} {
		if !strings.Contains(joined, want) {
			t.Fatalf("expected failure containing %q, got:\n%s", want, joined)
		}
	}
}

func TestParsers_SurfaceFlingerAndEglMtrack(t *testing.T) {
	sf := strings.Join([]string{
		"* Layer 0x1 (RosettaFallback#456)",
		"Display 123 (active) HWC layers:",
		"--------------------------------",
		" RosettaLayer-0#123",
		"  rel 0 | 1 | 0 | DEVICE | 0 | 0 0 1080 2400",
		"",
		"Planner is disabled",
		"+ Layer (RosettaFallback#456)",
	}, "\n")
	layers, fallbacks := parseSurfaceFlingerLayers(sf)
	if layers != 1 || fallbacks != 0 {
		t.Fatalf("parseSurfaceFlingerLayers got (%d, %d), want (1, 0) (hidden RosettaFallback outside HWC layers must be ignored)", layers, fallbacks)
	}
	mem := "  Native Heap    12000\n  EGL mtrack     49152    49152        0\n"
	got, ok, err := parseEglMtrackKiB(mem)
	if err != nil || !ok || got != 49152 {
		t.Fatalf("parseEglMtrackKiB got (%d, %v, %v), want (49152, true, nil)", got, ok, err)
	}
	if _, ok, err := parseEglMtrackKiB("  Native Heap    12000\n"); err != nil || ok {
		t.Fatalf("parseEglMtrackKiB missing line got ok=%v err=%v, want (false, nil)", ok, err)
	}
}

func TestCompareGfxBench_RejectsZeroedAndMissingAuditFields(t *testing.T) {
	base := writeTempJSONL(t, "before.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":777}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":60.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0,"mtrack_before_kib":10240,"mtrack_after_kib":10240,"mtrack_delta_kib":0}`,
	}, "\n")+"\n")

	cand := writeTempJSONL(t, "after.jsonl", strings.Join([]string{
		`{"suite":"gfx","case":"cross_group_image","ok":true,"checksum":999,"fps":100.0,"p50_ms":8.0,"p95_ms":10.0,"p99_ms":11.0,"max_ms":12.0,"gl_errors":0,"gbm_checksum":0}`,
		`{"suite":"gfx","case":"concurrent_pipe_latency","ok":true,"checksum":888,"fps":0.0,"p50_ms":14.0,"p95_ms":16.0,"p99_ms":17.0,"max_ms":18.0,"gl_errors":0}`,
		`{"suite":"gfx","case":"egl_mtrack_leak","ok":true,"checksum":0,"fps":0,"p50_ms":0,"p95_ms":0,"p99_ms":0,"max_ms":0,"gl_errors":0}`,
	}, "\n")+"\n")

	_, fails, err := compareGfxBench(base, cand)
	if err != nil {
		t.Fatalf("compareGfxBench unexpected err: %v", err)
	}
	joined := strings.Join(fails, "\n")
	for _, want := range []string{
		"gbm_checksum mismatch",
		"FPS regressed",
		"missing mtrack_delta_kib",
	} {
		if !strings.Contains(joined, want) {
			t.Fatalf("expected failure containing %q, got:\n%s", want, joined)
		}
	}
}

func TestDemuxDockerStream_RejectsCorruptAndOversizedFrames(t *testing.T) {
	badHeader := []byte(`{"message":"No such container"}`)
	if _, _, err := demuxDockerStream(bytes.NewReader(badHeader), nil); err == nil {
		t.Fatal("expected error for non-multiplexed JSON body, got nil")
	}

	var oversized [8]byte
	oversized[0] = 1
	binary.BigEndian.PutUint32(oversized[4:8], maxDockerFrameBytes+1)
	if _, _, err := demuxDockerStream(bytes.NewReader(oversized[:]), nil); err == nil {
		t.Fatal("expected error for oversized docker stream frame, got nil")
	}
}
