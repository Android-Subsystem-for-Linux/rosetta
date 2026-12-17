package main

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
)

const (
	gfxmarkImageRepo = "rosetta-gfxmark"
	gfxmarkImageTag  = "latest"
	gfxmarkImageRef  = gfxmarkImageRepo + ":" + gfxmarkImageTag

	targetGfxbench4Android = "//tests/bench/gfxmark:gfxbench4_android"
	targetGfxbench4Linux   = "//tests/bench/gfxmark:gfxbench4_linux"
	targetGfxbench4DataTar = "//tests/bench/gfxmark:gfxbench4_data_tar"
	targetGfxbench5Android = "//tests/bench/gfxmark:gfxbench5_android"
	targetGfxbench5Linux   = "//tests/bench/gfxmark:gfxbench5_linux"
	targetGfxbench5DataTar = "//tests/bench/gfxmark:gfxbench5_data_tar"
	targetVkmarkAndroid    = "//tests/bench/gfxmark:vkmark_android"
	targetVkmarkLinux      = "//tests/bench/gfxmark:vkmark_linux"
	targetOffscreenAndroid = "//tests/bench/gfxmark:vkmark_offscreen_android"
	targetOffscreenLinux   = "//tests/bench/gfxmark:vkmark_offscreen_linux"
	targetVkmarkDataTar    = "//tests/bench/gfxmark:vkmark_data_tar"
	targetAndroidLibcxx    = "//tests/bench/gfxmark:android_libcxx_shared"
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

type gfxmarkRunner struct {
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

// runGfxMark builds pinned official GFXBench 4.0, GFXBench 5.0, and/or vkmark targets through Bazel
// and runs them natively on Android and inside a Rosetta display container, alternating order across rounds.
func runGfxMark(t *tool, arguments []string) error {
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
	r := &gfxmarkRunner{
		t: t, suite: *suite, scenes: scenes, scenes5: scenes5, playTimeMs: *playTimeMs,
		textureType: *textureType, size: *size, duration: *duration, rounds: *rounds,
	}
	return r.execute()
}

func (r *gfxmarkRunner) hasSuite(name string) bool { return r.suite == "all" || r.suite == name }

func (r *gfxmarkRunner) execute() error {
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
		for round := range r.rounds {
			sides := []string{"native", "guest"}
			if round%2 == 1 {
				slices.Reverse(sides)
			}
			for _, side := range sides {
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
			}
		}
		sections = append(sections, summarizeGfxMark(s, allResults[s]["native"], allResults[s]["guest"]))
	}
	if err := writeJSON(filepath.Join(r.t.report, "results.json"), allResults); err != nil {
		return err
	}
	summary := strings.Join(sections, "\n\n")
	fmt.Println(summary)
	return os.WriteFile(filepath.Join(r.t.report, "summary.txt"), []byte(summary+"\n"), 0o644)
}

func (r *gfxmarkRunner) buildArtifacts() error {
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
		return fmt.Errorf("build gfxmark Bazel targets: %w", err)
	}
	r.artifacts = make(map[string]string, len(targets))
	for _, tgt := range targets {
		if r.artifacts[tgt], err = firstTargetOutput(outputs, tgt); err != nil {
			return err
		}
	}
	return nil
}

func (r *gfxmarkRunner) prepareDevice() error {
	if out, err := r.d.shell("dumpsys", "power"); err == nil && !strings.Contains(out, "mWakefulness=Awake") {
		_, _ = r.d.shell("input", "keyevent", "KEYCODE_WAKEUP")
		_, _ = r.d.shell("wm", "dismiss-keyguard")
		time.Sleep(400 * time.Millisecond)
	}
	if _, err := r.d.shell("am", "start", "-W", "-n", appPackage+"/"+appPackage+".MainActivity"); err != nil {
		return err
	}
	if _, err := r.d.shell("mkdir", "-p", r.d.path("ws"), r.d.path("vkmark-data")); err != nil {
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
		if _, err := r.d.shell("tar", "-xf", r.d.path("vkmark_data.tar"), "-C", r.d.path("vkmark-data")); err != nil {
			return fmt.Errorf("extract vkmark_data.tar on device: %w", err)
		}
		_, _ = r.d.shell("rm", "-f", r.d.path("vkmark_data.tar"))
	}
	if _, err := r.d.shell(append([]string{"chmod", "755"}, chmodPaths...)...); err != nil {
		return err
	}
	installed, _ := r.d.installed(appPackage)
	model, _ := r.d.shell("getprop", "ro.product.model")
	soc, _ := r.d.shell("getprop", "ro.soc.model")
	sdk, _ := r.d.shell("getprop", "ro.build.version.sdk")
	dump, _ := r.d.shell("dumpsys", "package", appPackage)
	commit, _ := exec.Command("git", "-C", r.t.root, "rev-parse", "HEAD").Output()
	return writeJSON(filepath.Join(r.t.report, "identity.json"), map[string]any{
		"device": r.t.serial, "model": model, "soc": soc, "sdk": sdk,
		"git_commit": strings.TrimSpace(string(commit)), "apk_sha256": installed,
		"debuggable": strings.Contains(dump, "DEBUGGABLE"),
		"suite":      r.suite, "scenes": r.scenes, "scenes5": r.scenes5, "play_time_ms": r.playTimeMs,
		"texture_type": r.textureType, "size": r.size, "duration": r.duration,
		"rounds": r.rounds, "mask": r.t.mask,
	})
}

func (r *gfxmarkRunner) importImage() error {
	libcPath, err := resolveRunfile(rlocGuestLibc)
	if err != nil {
		return fmt.Errorf("resolve guest glibc runfile: %w", err)
	}
	busyboxPath, err := resolveRunfile(rlocBusybox)
	if err != nil {
		return fmt.Errorf("resolve busybox runfile: %w", err)
	}
	digest, err := r.imageContentDigest(libcPath, busyboxPath)
	if err != nil {
		return err
	}
	if existing, ok, err := r.docker.imageLabel(gfxmarkImageRef, gfxmarkDigestLabel); err == nil && ok && existing == digest {
		fmt.Fprintf(os.Stderr, "gfxmark: reusing cached image %s (digest=%s)\n", gfxmarkImageRef, digest)
		return nil
	}
	tmp, err := os.CreateTemp("", "rosetta-gfxmark-*.tar")
	if err != nil {
		return fmt.Errorf("create temp image tar: %w", err)
	}
	defer func() { _ = os.Remove(tmp.Name()) }()
	if err := r.writeImageTar(tmp, filepath.Dir(libcPath), busyboxPath); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	fmt.Fprintf(os.Stderr, "gfxmark: importing container image %s (digest=%s)...\n", gfxmarkImageRef, digest)
	return r.docker.importImageFile(gfxmarkImageRepo, gfxmarkImageTag, tmp.Name(),
		map[string]string{gfxmarkDigestLabel: digest}, 10*time.Minute)
}

func (r *gfxmarkRunner) writeImageTar(w io.Writer, libDir, busyboxPath string) error {
	tw := tar.NewWriter(w)
	arch := &rootfsArchive{writer: tw, uid: 0, gid: 0}
	if err := arch.directories("bin", "etc", "lib", "lib/aarch64-linux-gnu", "lib64",
		"proc", "sys", "dev", "tmp", "mnt", "usr", "usr/lib", "usr/lib/vkmark",
		"usr/share", "usr/share/gfxbench4", "usr/share/gfxbench5", "usr/share/vkmark"); err != nil {
		return err
	}
	for name, text := range upstreamEtc {
		if err := arch.file("etc/"+name, []byte(text), 0o644); err != nil {
			return err
		}
	}
	entries, err := os.ReadDir(libDir)
	if err != nil {
		return fmt.Errorf("read guest glibc dir %s: %w", libDir, err)
	}
	for _, entry := range entries {
		if entry.IsDir() || !strings.Contains(entry.Name(), ".so") {
			continue
		}
		if err := arch.copy("lib/"+entry.Name(), filepath.Join(libDir, entry.Name())); err != nil {
			return err
		}
		if err := arch.symlink("lib/aarch64-linux-gnu/"+entry.Name(), "../"+entry.Name()); err != nil {
			return err
		}
	}
	if err := arch.copy("bin/busybox", busyboxPath); err != nil {
		return err
	}
	for _, applet := range []string{"sh", "sleep", "rm", "cat", "ls"} {
		if err := arch.symlink("bin/"+applet, "busybox"); err != nil {
			return err
		}
	}
	if r.hasSuite("gfxbench4") {
		if err := arch.copy("bin/gfxbench4", r.artifacts[targetGfxbench4Linux]); err != nil {
			return err
		}
		if err := copyTarIntoArchive(arch, r.artifacts[targetGfxbench4DataTar], "usr/share/gfxbench4"); err != nil {
			return err
		}
	}
	if r.hasSuite("gfxbench5") {
		if err := arch.copy("bin/gfxbench5", r.artifacts[targetGfxbench5Linux]); err != nil {
			return err
		}
		if err := copyTarIntoArchive(arch, r.artifacts[targetGfxbench5DataTar], "usr/share/gfxbench5"); err != nil {
			return err
		}
	}
	if r.hasSuite("vkmark") {
		if err := arch.copy("bin/vkmark", r.artifacts[targetVkmarkLinux]); err != nil {
			return err
		}
		if err := arch.copy("usr/lib/vkmark/offscreen.so", r.artifacts[targetOffscreenLinux]); err != nil {
			return err
		}
		if err := copyTarIntoArchive(arch, r.artifacts[targetVkmarkDataTar], "usr/share/vkmark"); err != nil {
			return err
		}
	}
	return tw.Close()
}

func copyTarIntoArchive(arch *rootfsArchive, tarPath, prefix string) error {
	f, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open data tar %s: %w", tarPath, err)
	}
	defer func() { _ = f.Close() }()
	created := map[string]bool{prefix: true}
	ensureParents := func(dst string) error {
		var missing []string
		for dir := path.Dir(dst); dir != "." && dir != "/" && !created[dir]; dir = path.Dir(dir) {
			missing = append(missing, dir)
		}
		slices.Reverse(missing)
		for _, d := range missing {
			if err := arch.directories(d); err != nil {
				return err
			}
			created[d] = true
		}
		return nil
	}
	tr := tar.NewReader(f)
	for {
		hdr, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return fmt.Errorf("read data tar %s: %w", tarPath, err)
		}
		name := strings.TrimPrefix(path.Clean(hdr.Name), "/")
		if name == "" || name == "." || strings.HasPrefix(name, "..") || hdr.Typeflag != tar.TypeReg {
			continue
		}
		dst := prefix + "/" + name
		if err := ensureParents(dst); err != nil {
			return err
		}
		if err := arch.writer.WriteHeader(&tar.Header{
			Name: dst, Mode: 0o644, Size: hdr.Size, Typeflag: tar.TypeReg, Uid: arch.uid, Gid: arch.gid,
		}); err != nil {
			return err
		}
		if _, err := io.Copy(arch.writer, tr); err != nil {
			return fmt.Errorf("stream entry %s from %s: %w", hdr.Name, tarPath, err)
		}
	}
}

func (r *gfxmarkRunner) execSide(side string, argv []string, timeout time.Duration, logName string) (string, string, error) {
	var stdout, stderr string
	if side == "native" {
		var outBuf, errBuf bytes.Buffer
		code, err := r.d.run(r.t.taskset(append([]string{"env", "LD_LIBRARY_PATH=" + r.d.dir}, argv...)), &outBuf, &errBuf)
		stdout, stderr = outBuf.String(), errBuf.String()
		if err != nil {
			return "", "", err
		}
		if code != 0 {
			return "", "", fmt.Errorf("exit %d\nstdout:\n%s\nstderr:\n%s", code, stdout, stderr)
		}
	} else {
		env := []string{"LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib:/mnt/asl/opt/graphics/lib/private:/mnt/asl/opt/graphics/lib/xta64"}
		id, err := r.docker.createContainer(gfxmarkImageRef, argv, map[string]string{"dev.asl.display": "true"}, env)
		if err != nil {
			return "", "", err
		}
		defer r.docker.removeContainer(id)
		if err := r.docker.startContainer(id); err != nil {
			return "", "", err
		}
		code, waitErr := r.docker.waitContainer(id, timeout)
		var logErr error
		stdout, stderr, logErr = r.docker.containerLogs(id)
		if logErr != nil {
			return "", "", logErr
		}
		if waitErr != nil {
			return "", "", waitErr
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

func (r *gfxmarkRunner) runVkmarkOne(side string, round int) (markRunResult, error) {
	fmt.Fprintf(os.Stderr, "gfxmark [vkmark] round %d %s (size=%s, duration=%ds)...\n", round, side, r.size, r.duration)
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
		fmt.Fprintf(os.Stderr, "gfxmark [vkmark] round %d %s -> Score %d (%d scenes, %s)\n",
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

func medianFloat64(vals []float64) float64 {
	if len(vals) == 0 {
		return 0
	}
	cp := slices.Clone(vals)
	slices.Sort(cp)
	if mid := len(cp) / 2; len(cp)%2 == 0 {
		return (cp[mid-1] + cp[mid]) / 2.0
	} else {
		return cp[mid]
	}
}

func summarizeGfxMark(suite string, nativeRuns, guestRuns []markRunResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "## %s (native vs guest, %d round(s) median)\n\n", suite, len(nativeRuns))
	if len(nativeRuns) > 0 && len(guestRuns) > 0 {
		writeGfxMarkDeviceHeader(&b, suite, nativeRuns[0], guestRuns[0])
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
		n, g := medianFloat64(nativeByScene[name]), medianFloat64(guestByScene[name])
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
		nm, gm := math.Round(medianFloat64(ns)), math.Round(medianFloat64(gs))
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

func writeGfxMarkDeviceHeader(b *strings.Builder, suite string, nat, gst markRunResult) {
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
		ng, nv := medianFloat64(nativeByScene[p[1]]), medianFloat64(nativeByScene[p[2]])
		gg, gv := medianFloat64(guestByScene[p[1]]), medianFloat64(guestByScene[p[2]])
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
