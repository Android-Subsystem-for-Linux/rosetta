package main

import (
	"bytes"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
)

const (
	gpubenchImageRepo = "rosetta-gpubench"
	gpubenchImageTag  = "latest"
	gpubenchImageRef  = gpubenchImageRepo + ":" + gpubenchImageTag

	targetGfxbench4Android = "//tests/bench/gpu:gfxbench4_android"
	targetGfxbench4Linux   = "//tests/bench/gpu:gfxbench4_linux"
	targetGfxbench4DataTar = "//tests/bench/gpu:gfxbench4_data_tar"
	targetGfxbench5Android = "//tests/bench/gpu:gfxbench5_android"
	targetGfxbench5Linux   = "//tests/bench/gpu:gfxbench5_linux"
	targetGfxbench5DataTar = "//tests/bench/gpu:gfxbench5_data_tar"
	targetVkmarkAndroid    = "//tests/bench/gpu:vkmark_android"
	targetVkmarkLinux      = "//tests/bench/gpu:vkmark_linux"
	targetOffscreenAndroid = "//tests/bench/gpu:vkmark_offscreen_android"
	targetOffscreenLinux   = "//tests/bench/gpu:vkmark_offscreen_linux"
	targetVkmarkDataTar    = "//tests/bench/gpu:vkmark_data_tar"
	targetAndroidLibcxx    = "//tests/bench/gpu:android_libcxx_shared"
)

var (
	reMarkScene = regexp.MustCompile(`^\s*(\[[^\]]+\]\s*.+?):\s+FPS:\s+(\d+)\s+FrameTime:\s+([0-9.]+)\s+ms`)
	reMarkScore = regexp.MustCompile(`vkmark\s+Score:\s+(\d+)`)
	reVKDevice  = regexp.MustCompile(`Device Name:\s+(.+)`)

	vkmarkDefaultBenchmarks = []string{
		"vertex:device-local=true", "vertex:device-local=false",
		"texture:anisotropy=0", "texture:anisotropy=16",
		"shading:shading=gouraud", "shading:shading=blinn-phong-inf",
		"shading:shading=phong", "shading:shading=cel",
		"effect2d:kernel=edge", "effect2d:kernel=blur",
		"desktop", "cube", "clear",
	}
)

type markSceneResult struct {
	Scene       string  `json:"scene"`
	FPS         float64 `json:"fps"`
	FrameTimeMs float64 `json:"frame_time_ms,omitempty"`
	Frames      float64 `json:"frames,omitempty"`
	ElapsedMs   float64 `json:"elapsed_ms,omitempty"`
}

type markRunResult struct {
	Suite         string            `json:"suite"`
	Side          string            `json:"side"`
	Device        string            `json:"device"`
	GLVersion     string            `json:"gl_version,omitempty"`
	VulkanDevice  string            `json:"vulkan_device,omitempty"`
	VulkanVersion string            `json:"vulkan_version,omitempty"`
	Score         int               `json:"score,omitempty"`
	Scenes        []markSceneResult `json:"scenes"`
	Warnings      []string          `json:"warnings,omitempty"`
}

type gpubenchRunner struct {
	t           *tool
	d           *device
	docker      *dockerTunnel
	artifacts   map[string]string
	suite       string
	scenes      []string
	scenes5     []string
	playTimeMs  int
	textureType string
	size        string
	duration    int
	rounds      int
}

// runGPUBench builds pinned official GFXBench 4.0, GFXBench 5.0, and/or vkmark targets through Bazel
// and runs them natively on Android and inside a Rosetta display container, alternating order across rounds.
func runGPUBench(t *tool, arguments []string) error {
	set := t.flags("[-suite all|gfxbench4|gfxbench5|vkmark] [-scenes LIST] [-scenes5 LIST] [-play-time 0] [-texture-type Auto|ETC2|ASTC] [-size 800x600] [-duration 5] [-rounds 1]")
	suite := set.String("suite", "all", "benchmark suite: all, gfxbench4, gfxbench5, or vkmark")
	scenesFlag := set.String("scenes", strings.Join(gfxbench4DefaultScenes, ","), "comma-separated GFXBench 4.0 test IDs")
	scenes5Flag := set.String("scenes5", strings.Join(gfxbench5DefaultScenes, ","), "comma-separated GFXBench 5.0 test IDs")
	playTimeMs := set.Int("play-time", 0, "GFXBench 4.0/5.0 play_time override in ms (0 = official 60-64.3s)")
	textureType := set.String("texture-type", "Auto", "GFXBench texture_type: Auto (ETC2 for 4.0, ASTC for 5.0), ETC2, or ASTC")
	size := set.String("size", "800x600", "vkmark offscreen render resolution WxH")
	duration := set.Int("duration", 5, "vkmark per-scene duration in seconds (10 = upstream default)")
	rounds := set.Int("rounds", 1, "alternating rounds (odd rounds run guest first)")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if !slices.Contains([]string{"all", "gfxbench4", "gfxbench5", "vkmark"}, *suite) {
		return fmt.Errorf("-suite must be all, gfxbench4, gfxbench5, or vkmark")
	}
	scenes, err := parseGfxbench4Scenes(*scenesFlag)
	if err != nil {
		return err
	}
	scenes5, err := parseGfxbench5Scenes(*scenes5Flag)
	if err != nil {
		return err
	}
	if err := validateGfxbenchOptions(*suite, *playTimeMs, *textureType); err != nil {
		return err
	}
	if *duration < 1 || *rounds < 1 {
		return fmt.Errorf("-duration and -rounds must be >= 1")
	}
	r := &gpubenchRunner{
		t: t, suite: *suite, scenes: scenes, scenes5: scenes5, playTimeMs: *playTimeMs,
		textureType: *textureType, size: *size, duration: *duration, rounds: *rounds,
	}
	return r.execute()
}

func (r *gpubenchRunner) hasSuite(name string) bool { return r.suite == "all" || r.suite == name }

func (r *gpubenchRunner) execute() error {
	if err := r.buildArtifacts(); err != nil {
		return err
	}
	var err error
	if r.d, err = r.t.open(); err != nil {
		return err
	}
	defer r.d.close()
	if err := r.prepareDevice(); err != nil {
		return err
	}
	if r.docker, err = startDockerTunnel(r.t.cli(), r.t.serial); err != nil {
		return err
	}
	defer r.docker.close()
	if err := r.importImage(); err != nil {
		return err
	}

	suites := []string{"gfxbench4", "gfxbench5", "vkmark"}
	if r.suite != "all" {
		suites = []string{r.suite}
	}
	allResults := map[string]map[string][]markRunResult{}
	var sections []string
	for _, s := range suites {
		allResults[s] = map[string][]markRunResult{"native": {}, "guest": {}}
		err = runBenchmarkRounds(r.rounds, nil, []string{"native", "guest"}, func(round int, _, side string) error {
			var res markRunResult
			switch s {
			case "gfxbench4":
				res, err = r.runGfxbench4Round(side, round)
			case "gfxbench5":
				res, err = r.runGfxbench5Round(side, round)
			default:
				res, err = r.runVkmarkOne(side, round)
			}
			if err != nil {
				return fmt.Errorf("%s round %d %s: %w", s, round, side, err)
			}
			allResults[s][side] = append(allResults[s][side], res)
			return nil
		}, nil)
		if err != nil {
			return err
		}
		sections = append(sections, summarizeGPUBench(s, allResults[s]["native"], allResults[s]["guest"]))
	}
	if err := writeJSON(filepath.Join(r.t.report, "results.json"), allResults); err != nil {
		return err
	}
	summary := strings.Join(sections, "\n\n")
	fmt.Println(summary)
	return os.WriteFile(filepath.Join(r.t.report, "summary.txt"), []byte(summary+"\n"), 0o644)
}

func (r *gpubenchRunner) buildArtifacts() error {
	targets := []string{targetAndroidLibcxx}
	if r.hasSuite("gfxbench4") {
		targets = append(targets, targetGfxbench4Android, targetGfxbench4Linux, targetGfxbench4DataTar)
	}
	if r.hasSuite("gfxbench5") {
		targets = append(targets, targetGfxbench5Android, targetGfxbench5Linux, targetGfxbench5DataTar)
	}
	if r.hasSuite("vkmark") {
		targets = append(targets, targetVkmarkAndroid, targetVkmarkLinux, targetOffscreenAndroid, targetOffscreenLinux, targetVkmarkDataTar)
	}
	outputs, _, err := r.t.bazelBuildOutputs("", targets...)
	if err != nil {
		return fmt.Errorf("build gpubench Bazel targets: %w", err)
	}
	r.artifacts = make(map[string]string, len(targets))
	for _, tgt := range targets {
		if r.artifacts[tgt], err = firstTargetOutput(outputs, tgt); err != nil {
			return err
		}
	}
	return nil
}

func (r *gpubenchRunner) prepareDevice() error {
	r.d.EnsureScreenAwake()
	if err := r.d.startMainActivity(); err != nil {
		return err
	}
	if _, err := r.d.Shell("mkdir", "-p", r.d.path("ws"), r.d.path("vkmark-data")); err != nil {
		return err
	}
	if err := r.d.push(r.artifacts[targetAndroidLibcxx], "libc++_shared.so"); err != nil {
		return err
	}
	var chmodPaths []string
	if r.hasSuite("gfxbench4") {
		if err := r.d.push(r.artifacts[targetGfxbench4Android], "gfxbench4"); err != nil {
			return err
		}
		chmodPaths = append(chmodPaths, r.d.path("gfxbench4"))
		if err := r.prepareNativeGfxbench4Data(); err != nil {
			return err
		}
	}
	if r.hasSuite("gfxbench5") {
		if err := r.d.push(r.artifacts[targetGfxbench5Android], "gfxbench5"); err != nil {
			return err
		}
		chmodPaths = append(chmodPaths, r.d.path("gfxbench5"))
		if err := r.prepareNativeGfxbench5Data(); err != nil {
			return err
		}
	}
	if r.hasSuite("vkmark") {
		if err := r.d.push(r.artifacts[targetVkmarkAndroid], "vkmark"); err != nil {
			return err
		}
		if err := r.d.push(r.artifacts[targetOffscreenAndroid], "ws/offscreen.so"); err != nil {
			return err
		}
		chmodPaths = append(chmodPaths, r.d.path("vkmark"), r.d.path("ws/offscreen.so"))
		if err := r.d.push(r.artifacts[targetVkmarkDataTar], "vkmark_data.tar"); err != nil {
			return err
		}
		if _, err := r.d.Shell("tar", "-xf", r.d.path("vkmark_data.tar"), "-C", r.d.path("vkmark-data")); err != nil {
			return fmt.Errorf("extract vkmark_data.tar on device: %w", err)
		}
		_, _ = r.d.Shell("rm", "-f", r.d.path("vkmark_data.tar"))
	}
	if _, err := r.d.Shell(append([]string{"chmod", "755"}, chmodPaths...)...); err != nil {
		return err
	}
	meta, _ := r.t.collectDeviceMeta(r.d, appPackage, false)
	identity := meta.gfxIdentity()
	identity["suite"] = r.suite
	identity["scenes"] = r.scenes
	identity["scenes5"] = r.scenes5
	identity["play_time_ms"] = r.playTimeMs
	identity["texture_type"] = r.textureType
	identity["size"] = r.size
	identity["duration"] = r.duration
	identity["rounds"] = r.rounds
	identity["mask"] = r.t.mask
	return writeJSON(filepath.Join(r.t.report, "identity.json"), identity)
}

func (r *gpubenchRunner) importImage() error {
	libcPath, busyboxPath, err := resolveGlibcAndBusybox()
	if err != nil {
		return err
	}
	digest, err := r.imageContentDigest(libcPath, busyboxPath)
	if err != nil {
		return err
	}
	if existing, ok, err := r.docker.imageLabel(gpubenchImageRef, gpubenchDigestLabel); err == nil && ok && existing == digest {
		fmt.Fprintf(os.Stderr, "gpubench: reusing cached image %s (digest=%s)\n", gpubenchImageRef, digest)
		return nil
	}
	tmp, err := os.CreateTemp("", "rosetta-gpubench-*.tar")
	if err != nil {
		return fmt.Errorf("create temp image tar: %w", err)
	}
	tmpPath := tmp.Name()
	_ = tmp.Close()
	defer func() { _ = os.Remove(tmpPath) }()
	if err := writeTarFile(tmpPath, 0, 0, r.buildImageTar); err != nil {
		return err
	}
	fmt.Fprintf(os.Stderr, "gpubench: importing container image %s (digest=%s)...\n", gpubenchImageRef, digest)
	return r.docker.importImageFile(gpubenchImageRepo, gpubenchImageTag, tmpPath,
		map[string]string{gpubenchDigestLabel: digest}, 10*time.Minute)
}

func (r *gpubenchRunner) buildImageTar(b *tarBuilder) error {
	extraDirs := []string{"usr", "usr/lib", "usr/lib/vkmark", "usr/share", "usr/share/gfxbench4", "usr/share/gfxbench5", "usr/share/vkmark"}
	if err := b.addGlibcAndBusybox(extraDirs, []string{"sh", "sleep", "rm", "cat", "ls"}); err != nil {
		return err
	}
	if r.hasSuite("gfxbench4") {
		if err := b.copyFile("bin/gfxbench4", r.artifacts[targetGfxbench4Linux]); err != nil {
			return err
		}
		if err := b.addTarRegFiles(r.artifacts[targetGfxbench4DataTar], "usr/share/gfxbench4"); err != nil {
			return err
		}
	}
	if r.hasSuite("gfxbench5") {
		if err := b.copyFile("bin/gfxbench5", r.artifacts[targetGfxbench5Linux]); err != nil {
			return err
		}
		if err := b.addTarRegFiles(r.artifacts[targetGfxbench5DataTar], "usr/share/gfxbench5"); err != nil {
			return err
		}
	}
	if r.hasSuite("vkmark") {
		if err := b.copyFile("bin/vkmark", r.artifacts[targetVkmarkLinux]); err != nil {
			return err
		}
		if err := b.copyFile("usr/lib/vkmark/offscreen.so", r.artifacts[targetOffscreenLinux]); err != nil {
			return err
		}
		if err := b.addTarRegFiles(r.artifacts[targetVkmarkDataTar], "usr/share/vkmark"); err != nil {
			return err
		}
	}
	return nil
}

func (r *gpubenchRunner) execSide(side string, argv []string, timeout time.Duration, logName string) (string, string, error) {
	var stdout, stderr string
	if side == "native" {
		var outBuf, errBuf bytes.Buffer
		code, err := r.d.Run(r.t.taskset(append([]string{"env", "LD_LIBRARY_PATH=" + r.d.dir}, argv...)), &outBuf, &errBuf)
		stdout, stderr = outBuf.String(), errBuf.String()
		if err != nil {
			return "", "", err
		}
		if code != 0 {
			return "", "", fmt.Errorf("exit %d\nstdout:\n%s\nstderr:\n%s", code, stdout, stderr)
		}
	} else {
		env := []string{"LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib:/mnt/asl/opt/graphics/lib/private:/mnt/asl/opt/graphics/lib/xta64"}
		var code int
		var err error
		stdout, stderr, code, err = r.docker.runContainer(gpubenchImageRef, argv, map[string]string{"dev.asl.display": "true"}, env, timeout)
		if err != nil {
			return "", "", err
		}
		if code != 0 {
			return "", "", fmt.Errorf("container exit %d\nstdout:\n%s\nstderr:\n%s", code, stdout, stderr)
		}
	}
	combined := stdout
	if strings.TrimSpace(stderr) != "" {
		combined += "\n--- stderr ---\n" + stderr
	}
	if err := os.WriteFile(filepath.Join(r.t.report, logName), []byte(combined), 0o644); err != nil {
		return "", "", err
	}
	return stdout, stderr, nil
}

func (r *gpubenchRunner) runVkmarkOne(side string, round int) (markRunResult, error) {
	fmt.Fprintf(os.Stderr, "gpubench [vkmark] round %d %s (size=%s, duration=%ds)...\n", round, side, r.size, r.duration)
	bin, dataDir, wsDir := "/bin/vkmark", "/usr/share/vkmark", "/usr/lib/vkmark"
	if side == "native" {
		bin, dataDir, wsDir = r.d.path("vkmark"), r.d.path("vkmark-data"), r.d.path("ws")
	}
	argv := []string{bin, "--winsys-dir", wsDir, "--winsys", "offscreen", "--data-dir", dataDir, "--size", r.size}
	if r.duration != 10 {
		argv = append(argv, "-b", fmt.Sprintf(":duration=%d.0", r.duration))
		for _, bench := range vkmarkDefaultBenchmarks {
			argv = append(argv, "-b", bench)
		}
	}
	timeout := time.Duration(max(r.duration*45, 180)) * time.Second
	stdout, stderr, err := r.execSide(side, argv, timeout, fmt.Sprintf("vkmark-%s-round%d.log", side, round))
	if err != nil {
		return markRunResult{}, err
	}
	res, err := parseVkmarkOutput(side, stdout, stderr)
	if err == nil {
		fmt.Fprintf(os.Stderr, "gpubench [vkmark] round %d %s -> Score %d (%d scenes, %s)\n",
			round, side, res.Score, len(res.Scenes), res.Device)
	}
	return res, err
}

func parseVkmarkOutput(side, stdout, stderr string) (markRunResult, error) {
	res := markRunResult{Suite: "vkmark", Side: side}
	for _, raw := range strings.Split(stdout, "\n") {
		line := strings.TrimSpace(raw)
		if m := reVKDevice.FindStringSubmatch(line); m != nil {
			res.Device = strings.TrimSpace(m[1])
		}
		if m := reMarkScene.FindStringSubmatch(line); m != nil {
			fps, _ := strconv.ParseFloat(m[2], 64)
			ft, _ := strconv.ParseFloat(m[3], 64)
			res.Scenes = append(res.Scenes, markSceneResult{
				Scene: strings.Join(strings.Fields(m[1]), " "), FPS: fps, FrameTimeMs: ft,
			})
		}
		if m := reMarkScore.FindStringSubmatch(line); m != nil {
			res.Score, _ = strconv.Atoi(m[1])
		}
	}
	for _, raw := range strings.Split(stderr, "\n") {
		if line := strings.TrimSpace(raw); strings.HasPrefix(line, "Warning:") || strings.HasPrefix(line, "Error:") {
			res.Warnings = append(res.Warnings, line)
		}
	}
	if res.Score == 0 || len(res.Scenes) == 0 {
		return res, fmt.Errorf("incomplete vkmark output (score=%d, scenes=%d)", res.Score, len(res.Scenes))
	}
	return res, nil
}

func summarizeGPUBench(suite string, nativeRuns, guestRuns []markRunResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "## %s (native vs guest, %d round(s) median)\n\n", suite, len(nativeRuns))
	if len(nativeRuns) > 0 && len(guestRuns) > 0 {
		writeGPUBenchDeviceHeader(&b, suite, nativeRuns[0], guestRuns[0])
		if len(guestRuns[0].Warnings) > 0 {
			fmt.Fprintf(&b, "- Guest warnings: `%s`\n", strings.Join(guestRuns[0].Warnings, "; "))
		}
		b.WriteString("\n")
	}
	b.WriteString("| Scene | Native FPS | Guest FPS | Guest / Native |\n|---|---:|---:|---:|\n")

	var sceneOrder []string
	nativeByScene, guestByScene := map[string][]float64{}, map[string][]float64{}
	for _, run := range nativeRuns {
		for _, s := range run.Scenes {
			if _, ok := nativeByScene[s.Scene]; !ok {
				sceneOrder = append(sceneOrder, s.Scene)
			}
			nativeByScene[s.Scene] = append(nativeByScene[s.Scene], s.FPS)
		}
	}
	for _, run := range guestRuns {
		for _, s := range run.Scenes {
			guestByScene[s.Scene] = append(guestByScene[s.Scene], s.FPS)
		}
	}
	var logSum float64
	ratioCount := 0
	fpsFmt := "%.2f"
	if suite == "vkmark" {
		fpsFmt = "%.0f"
	}
	for _, name := range sceneOrder {
		n, g := median(nativeByScene[name]), median(guestByScene[name])
		pct := "-"
		if n > 0 && g > 0 {
			pct = fmt.Sprintf("%.1f%%", g*100.0/n)
			logSum += math.Log(g / n)
			ratioCount++
		}
		fmt.Fprintf(&b, "| `%s` | "+fpsFmt+" | "+fpsFmt+" | %s |\n", name, n, g, pct)
	}
	if suite == "vkmark" {
		var ns, gs []float64
		for _, r := range nativeRuns {
			ns = append(ns, float64(r.Score))
		}
		for _, r := range guestRuns {
			gs = append(gs, float64(r.Score))
		}
		nm, gm := math.Round(median(ns)), math.Round(median(gs))
		pct := "-"
		if nm > 0 {
			pct = fmt.Sprintf("%.1f%%", gm*100.0/nm)
		}
		fmt.Fprintf(&b, "| **vkmark Score** | **%.0f** | **%.0f** | **%s** |\n", nm, gm, pct)
	} else if ratioCount > 0 {
		fmt.Fprintf(&b, "| **Geometric Mean** | - | - | **%.1f%%** |\n", math.Exp(logSum/float64(ratioCount))*100.0)
	}
	if suite == "gfxbench5" {
		writeGfxbench5APIComparison(&b, nativeByScene, guestByScene)
	}
	return b.String()
}

func writeGPUBenchDeviceHeader(b *strings.Builder, suite string, nat, gst markRunResult) {
	if suite == "gfxbench5" {
		if nat.GLVersion != "" || gst.GLVersion != "" {
			fmt.Fprintf(b, "- Native GLES: `%s` (`%s`)\n- Guest GLES: `%s` (`%s`)\n",
				nat.Device, nat.GLVersion, gst.Device, gst.GLVersion)
		}
		if nat.VulkanDevice != "" || gst.VulkanDevice != "" {
			fmt.Fprintf(b, "- Native Vulkan: `%s` (`%s`)\n- Guest Vulkan: `%s` (`%s`)\n",
				nat.VulkanDevice, nat.VulkanVersion, gst.VulkanDevice, gst.VulkanVersion)
		}
		return
	}
	fmt.Fprintf(b, "- Native device: `%s`\n- Guest device: `%s`\n", nat.Device, gst.Device)
}

func writeGfxbench5APIComparison(b *strings.Builder, nativeByScene, guestByScene map[string][]float64) {
	pairs := [][3]string{
		{"Normal (1080p)", "gl_5_normal_off", "vulkan_5_normal_off"},
		{"High (1440p)", "gl_5_high_off", "vulkan_5_high_off"},
	}
	var rows []string
	for _, p := range pairs {
		ng, nv := median(nativeByScene[p[1]]), median(nativeByScene[p[2]])
		gg, gv := median(guestByScene[p[1]]), median(guestByScene[p[2]])
		if ng <= 0 || nv <= 0 || gg <= 0 || gv <= 0 {
			continue
		}
		rows = append(rows, fmt.Sprintf("| %s | %.2f / %.2f (**%.1f%%**) | %.2f / %.2f (**%.1f%%**) |",
			p[0], nv, ng, nv*100.0/ng, gv, gg, gv*100.0/gg))
	}
	if len(rows) == 0 {
		return
	}
	b.WriteString("\n### Vulkan / OpenGL ES 3.2 (same Aztec Ruins scene)\n\n")
	b.WriteString("| Tier | Native VK / ES 3.2 | Guest VK / ES 3.2 |\n|---|---:|---:|\n")
	for _, row := range rows {
		b.WriteString(row + "\n")
	}
}
