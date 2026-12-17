package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

var (
	reAslLayer    = regexp.MustCompile(`AslLayer-\d+`)
	reAslFallback = regexp.MustCompile(`AslFallback`)
	reEglMtrack   = regexp.MustCompile(`EGL mtrack\s+(\d+)`)
)

type gfxRecord struct {
	Suite           string  `json:"suite"`
	Case            string  `json:"case"`
	OK              bool    `json:"ok"`
	Checksum        uint64  `json:"checksum"`
	FPS             float64 `json:"fps"`
	P50MS           float64 `json:"p50_ms"`
	P95MS           float64 `json:"p95_ms"`
	P99MS           float64 `json:"p99_ms"`
	MaxMS           float64 `json:"max_ms"`
	GLErrors        uint32  `json:"gl_errors"`
	LiveContexts    uint32  `json:"live_contexts"`
	TargetContexts  uint32  `json:"target_contexts"`
	GBMChecksum     uint64  `json:"gbm_checksum"`
	SFAslLayer      *int    `json:"sf_asl_layer"`
	SFAslFallback   *int    `json:"sf_asl_fallback"`
	MtrackBeforeKiB *int64  `json:"mtrack_before_kib"`
	MtrackAfterKiB  *int64  `json:"mtrack_after_kib"`
	MtrackDeltaKiB  *int64  `json:"mtrack_delta_kib"`
	Error           string  `json:"error"`
}

const (
	gfxMaxFpsDropRatio     = 0.20
	gfxMaxP95IncreaseRatio = 0.30
	gfxP95NoiseFloorMS     = 1.0
	gfxMaxMtrackLeakKiB    = 4096
)

var gfxCaseOrder = []string{
	"context_capacity",
	"cross_group_image",
	"concurrent_pipe_latency",
	"compressed_textures",
	"desktop_gl_mobileglues",
	"persistent_buffer_storage",
	"kms_scanout_xrgb8888",
	"kms_scanout_abgr8888",
	"egl_mtrack_leak",
}

// runGraphicsCompare compares a baseline JSONL against a candidate JSONL and fails on any
// correctness, scanout tier, context capacity, memory leak, or performance regression.
func runGraphicsCompare(t *tool, arguments []string) error {
	if len(arguments) != 2 {
		return fmt.Errorf("usage: %s BASELINE.jsonl CANDIDATE.jsonl", t.name)
	}
	table, failures, err := compareGraphics(t.path(arguments[0]), t.path(arguments[1]))
	if err != nil {
		return fmt.Errorf("graphics-compare: %w", err)
	}
	fmt.Println(table)
	if len(failures) > 0 {
		for _, f := range failures {
			fmt.Fprintln(os.Stderr, "FAIL:", f)
		}
		return fmt.Errorf("graphics regression gate failed with %d violation(s)", len(failures))
	}
	return nil
}

func readGfxJSONL(path string) (map[string]gfxRecord, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer func() { _ = file.Close() }()

	records := map[string]gfxRecord{}
	scanner := bufio.NewScanner(file)
	for lineNo := 1; scanner.Scan(); lineNo++ {
		line := strings.TrimSpace(scanner.Text())
		if !strings.HasPrefix(line, "{") || !strings.Contains(line, `"suite":"gfx"`) {
			continue
		}
		var rec gfxRecord
		if err := json.Unmarshal([]byte(line), &rec); err != nil {
			return nil, fmt.Errorf("%s:%d: corrupt gfx JSONL: %w", path, lineNo, err)
		}
		if rec.Suite != "gfx" {
			continue
		}
		if rec.Case == "" {
			return nil, fmt.Errorf("%s:%d: missing case field", path, lineNo)
		}
		records[rec.Case] = rec
	}
	if err := scanner.Err(); err != nil {
		return nil, err
	}
	if len(records) == 0 {
		return nil, fmt.Errorf("%s: contains no gfx benchmark records", path)
	}
	return records, nil
}

func orderedCases(a, b map[string]gfxRecord) []string {
	seen := map[string]bool{}
	var out []string
	for _, c := range gfxCaseOrder {
		_, inA := a[c]
		_, inB := b[c]
		if inA || inB {
			out = append(out, c)
			seen[c] = true
		}
	}
	var extras []string
	for c := range a {
		if !seen[c] {
			extras = append(extras, c)
			seen[c] = true
		}
	}
	for c := range b {
		if !seen[c] {
			extras = append(extras, c)
			seen[c] = true
		}
	}
	sort.Strings(extras)
	return append(out, extras...)
}

// compareGraphics returns a Markdown comparison table plus a slice of gate violations.
func compareGraphics(baselinePath, candidatePath string) (string, []string, error) {
	baseMap, err := readGfxJSONL(baselinePath)
	if err != nil {
		return "", nil, err
	}
	candMap, err := readGfxJSONL(candidatePath)
	if err != nil {
		return "", nil, err
	}

	lines := []string{
		"| 用例 | 状态 | 基线 FPS / p95 / max | 候选 FPS / p95 / max | 变化 | 审计详情 |",
		"|---|---|---:|---:|---:|---|",
	}
	var failures []string

	for _, name := range orderedCases(baseMap, candMap) {
		base, hasBase := baseMap[name]
		cand, hasCand := candMap[name]
		if !hasCand {
			failures = append(failures, fmt.Sprintf("%s: missing in candidate", name))
			lines = append(lines, fmt.Sprintf("| %s | MISSING | %s | - | - | missing in candidate |", name, formatMetrics(base)))
			continue
		}

		caseFails := auditCandidateRecord(name, base, hasBase, cand)
		failures = append(failures, caseFails...)

		status := "PASS"
		if len(caseFails) > 0 {
			status = "FAIL"
		}
		baseCol := "-"
		deltaCol := "-"
		if hasBase {
			baseCol = formatMetrics(base)
			if base.OK && cand.OK && base.FPS > 0 && cand.FPS > 0 {
				deltaCol = fmt.Sprintf("%.2fx FPS", cand.FPS/base.FPS)
			} else if !base.OK && cand.OK {
				deltaCol = "FIXED"
			}
		}
		lines = append(lines, fmt.Sprintf("| %s | %s | %s | %s | %s | %s |",
			name, status, baseCol, formatMetrics(cand), deltaCol, formatAuditNote(cand)))
	}
	return strings.Join(lines, "\n"), failures, nil
}

func auditCandidateRecord(name string, base gfxRecord, hasBase bool, cand gfxRecord) []string {
	var fails []string
	if !cand.OK {
		fails = append(fails, fmt.Sprintf("%s: candidate failed (gl_errors=%d, error=%q)", name, cand.GLErrors, cand.Error))
	}
	if cand.GLErrors > 0 {
		fails = append(fails, fmt.Sprintf("%s: gl_errors=%d (must be 0)", name, cand.GLErrors))
	}
	if name == "context_capacity" {
		target := cand.TargetContexts
		if target == 0 {
			target = graphicsDefaultCtx
		}
		if cand.LiveContexts < target {
			fails = append(fails, fmt.Sprintf("%s: live_contexts=%d < target=%d", name, cand.LiveContexts, target))
		}
	}
	if strings.HasPrefix(name, "kms_scanout_") {
		switch {
		case cand.SFAslLayer == nil || cand.SFAslFallback == nil:
			fails = append(fails, fmt.Sprintf("%s: missing SurfaceFlinger layer audit fields", name))
		case *cand.SFAslLayer == 0 && *cand.SFAslFallback == 0:
			fails = append(fails, fmt.Sprintf("%s: surface_not_attached (AslLayer=0, AslFallback=0)", name))
		case *cand.SFAslLayer == 0 || *cand.SFAslFallback > 0:
			fails = append(fails, fmt.Sprintf("%s: expected Tier 1 scanout (AslLayer=%d, AslFallback=%d)",
				name, *cand.SFAslLayer, *cand.SFAslFallback))
		}
	}
	if name == "egl_mtrack_leak" {
		if cand.MtrackDeltaKiB == nil {
			fails = append(fails, fmt.Sprintf("%s: missing mtrack_delta_kib audit field", name))
		} else if *cand.MtrackDeltaKiB > gfxMaxMtrackLeakKiB {
			fails = append(fails, fmt.Sprintf("%s: EGL mtrack leaked +%d KiB (limit %d KiB)",
				name, *cand.MtrackDeltaKiB, gfxMaxMtrackLeakKiB))
		}
	}
	if hasBase && base.OK && cand.OK {
		if base.Checksum != 0 && cand.Checksum != base.Checksum {
			fails = append(fails, fmt.Sprintf("%s: checksum mismatch (base=%d, cand=%d)", name, base.Checksum, cand.Checksum))
		}
		if base.GBMChecksum != 0 && cand.GBMChecksum != base.GBMChecksum {
			fails = append(fails, fmt.Sprintf("%s: gbm_checksum mismatch (base=%d, cand=%d)", name, base.GBMChecksum, cand.GBMChecksum))
		}
		if base.FPS > 0 && cand.FPS < base.FPS*(1.0-gfxMaxFpsDropRatio) {
			fails = append(fails, fmt.Sprintf("%s: FPS regressed %.2f -> %.2f (>%.0f%% drop)",
				name, base.FPS, cand.FPS, gfxMaxFpsDropRatio*100))
		}
		if base.P95MS > 0 && cand.P95MS > base.P95MS*(1.0+gfxMaxP95IncreaseRatio) &&
			cand.P95MS-base.P95MS > gfxP95NoiseFloorMS {
			fails = append(fails, fmt.Sprintf("%s: p95 latency regressed %.2fms -> %.2fms",
				name, base.P95MS, cand.P95MS))
		}
	}
	return fails
}

func formatMetrics(rec gfxRecord) string {
	if rec.Case == "egl_mtrack_leak" && rec.MtrackDeltaKiB != nil {
		return fmt.Sprintf("%+d KiB", *rec.MtrackDeltaKiB)
	}
	return fmt.Sprintf("%.1f / %.2f / %.2f ms", rec.FPS, rec.P95MS, rec.MaxMS)
}

func formatAuditNote(rec gfxRecord) string {
	var parts []string
	if rec.TargetContexts > 0 {
		parts = append(parts, fmt.Sprintf("ctx=%d/%d", rec.LiveContexts, rec.TargetContexts))
	}
	if rec.SFAslLayer != nil && rec.SFAslFallback != nil {
		parts = append(parts, fmt.Sprintf("Layer=%d Fallback=%d", *rec.SFAslLayer, *rec.SFAslFallback))
	}
	if rec.MtrackBeforeKiB != nil && rec.MtrackAfterKiB != nil && rec.MtrackDeltaKiB != nil {
		parts = append(parts, fmt.Sprintf("mtrack %d->%d (%+d KiB)", *rec.MtrackBeforeKiB, *rec.MtrackAfterKiB, *rec.MtrackDeltaKiB))
	}
	if rec.Error != "" {
		parts = append(parts, rec.Error)
	}
	if len(parts) == 0 {
		return "ok"
	}
	return strings.Join(parts, "; ")
}

func summarizeNativeVsGuest(nativePath, guestPath string) (string, error) {
	natMap, err := readGfxJSONL(nativePath)
	if err != nil {
		return "", err
	}
	gstMap, err := readGfxJSONL(guestPath)
	if err != nil {
		return "", err
	}
	lines := []string{
		"| 用例 | 原生 FPS / p95 / max | 客体 FPS / p95 / max | 客体状态 | 审计详情 |",
		"|---|---:|---:|---|---|",
	}
	for _, name := range orderedCases(natMap, gstMap) {
		nat, hasNat := natMap[name]
		gst, hasGst := gstMap[name]
		natCol := "-"
		if hasNat {
			natCol = formatMetrics(nat)
		}
		gstCol := "-"
		status := "MISSING"
		note := "-"
		if hasGst {
			gstCol = formatMetrics(gst)
			if gst.OK && gst.GLErrors == 0 {
				status = "PASS"
			} else {
				status = "FAIL"
			}
			note = formatAuditNote(gst)
			if hasNat && nat.OK && gst.OK && nat.Checksum != 0 && gst.Checksum != nat.Checksum {
				status = "CHECKSUM_DIFF"
			}
		}
		lines = append(lines, fmt.Sprintf("| %s | %s | %s | %s | %s |", name, natCol, gstCol, status, note))
	}
	return strings.Join(lines, "\n"), nil
}

func parseSurfaceFlingerLayers(dump string) (layers, fallbacks int) {
	// Prefer the active HWC layers table so hidden/retained child SurfaceControls (such as an
	// invisible AslFallback slot kept after switching back to Tier 1 direct scanout) are not
	// miscounted as actively composited layers.
	lines := strings.Split(dump, "\n")
	hasHwcSection := strings.Contains(dump, "HWC layers:")
	seenLayers := map[string]struct{}{}
	seenFallbacks := map[string]struct{}{}
	inHwc := !hasHwcSection
	for _, line := range lines {
		if hasHwcSection {
			if strings.Contains(line, "HWC layers:") {
				inHwc = true
				continue
			}
			if inHwc && (strings.TrimSpace(line) == "" ||
				strings.HasPrefix(line, "Planner") ||
				strings.HasPrefix(line, "h/w composer state:")) {
				inHwc = false
				continue
			}
		}
		if !inHwc {
			continue
		}
		if m := reAslLayer.FindString(line); m != "" {
			seenLayers[m] = struct{}{}
		}
		if reAslFallback.MatchString(line) {
			seenFallbacks["AslFallback"] = struct{}{}
		}
	}
	return len(seenLayers), len(seenFallbacks)
}

func parseEglMtrackKiB(meminfo string) (int64, bool, error) {
	m := reEglMtrack.FindStringSubmatch(meminfo)
	if len(m) < 2 {
		return 0, false, nil
	}
	v, err := strconv.ParseInt(m[1], 10, 64)
	if err != nil {
		return 0, false, err
	}
	return v, true, nil
}

type desktopAuditReport struct {
	Desktop      string   `json:"desktop"`
	AslLayers    int      `json:"sf_asl_layer"`
	AslFallback  int      `json:"sf_asl_fallback"`
	BadAllocHits int      `json:"egl_bad_alloc_hits"`
	NoFboHits    int      `json:"offscreen_no_fbo_hits"`
	GlErr500Hits int      `json:"gl_error_0x500_hits"`
	TopSnippet   []string `json:"top_snippet"`
}

func (a desktopAuditReport) summary() string {
	return fmt.Sprintf(
		"- SurfaceFlinger: AslLayer=%d, AslFallback=%d\n"+
			"- Logcat anomalies: EGL_BAD_ALLOC=%d, OffscreenQuickView=%d, GL_error_0x500=%d\n",
		a.AslLayers, a.AslFallback, a.BadAllocHits, a.NoFboHits, a.GlErr500Hits,
	)
}

func extractGfxJSONL(raw string) []string {
	var lines []string
	for _, line := range strings.Split(raw, "\n") {
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "{") && strings.Contains(trimmed, `"suite":"gfx"`) {
			lines = append(lines, trimmed)
		}
	}
	return lines
}
