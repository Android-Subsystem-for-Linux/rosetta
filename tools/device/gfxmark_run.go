package main

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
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

	targetGlmark2Android   = "//tests/bench/gfxmark:glmark2_es2_android"
	targetGlmark2Linux     = "//tests/bench/gfxmark:glmark2_es2_linux"
	targetVkmarkAndroid    = "//tests/bench/gfxmark:vkmark_android"
	targetVkmarkLinux      = "//tests/bench/gfxmark:vkmark_linux"
	targetOffscreenAndroid = "//tests/bench/gfxmark:vkmark_offscreen_android"
	targetOffscreenLinux   = "//tests/bench/gfxmark:vkmark_offscreen_linux"
	targetGlmark2DataTar   = "//tests/bench/gfxmark:glmark2_data_tar"
	targetVkmarkDataTar    = "//tests/bench/gfxmark:vkmark_data_tar"
	targetAndroidLibcxx    = "//tests/bench/gfxmark:android_libcxx_shared"
)

var (
	// Matches glmark2 and vkmark per-scene lines such as:
	//   [build] use-vbo=true: FPS: 4783 FrameTime: 0.209 ms
	//   [desktop] blur-radius=5:effect=blur:passes=1:separable=true:windows=4: FPS: 957 FrameTime: 1.045 ms
	reMarkScene = regexp.MustCompile(`^\s*(\[[^\]]+\]\s*.+?):\s+FPS:\s+(\d+)\s+FrameTime:\s+([0-9.]+)\s+ms`)
	reMarkScore = regexp.MustCompile(`(glmark2|vkmark)\s+Score:\s+(\d+)`)
	reGLRender  = regexp.MustCompile(`GL_RENDERER:\s+(.+)`)
	reVKDevice  = regexp.MustCompile(`Device Name:\s+(.+)`)
)

// Official DefaultBenchmarks lists from pinned glmark2 and vkmark sources.
// Used when -duration differs from upstream's 10s default so 100% of official scenes still run.
var glmark2DefaultBenchmarks = []string{
	"build:use-vbo=false",
	"build:use-vbo=true",
	"texture:texture-filter=nearest",
	"texture:texture-filter=linear",
	"texture:texture-filter=mipmap",
	"shading:shading=gouraud",
	"shading:shading=blinn-phong-inf",
	"shading:shading=phong",
	"shading:shading=cel",
	"bump:bump-render=high-poly",
	"bump:bump-render=normals",
	"bump:bump-render=height",
	"effect2d:kernel=0,1,0;1,-4,1;0,1,0;",
	"effect2d:kernel=1,1,1,1,1;1,1,1,1,1;1,1,1,1,1;",
	"pulsar:quads=5:texture=false:light=false",
	"desktop:windows=4:effect=blur:blur-radius=5:passes=1:separable=true",
	"desktop:windows=4:effect=shadow",
	"buffer:update-fraction=0.5:update-dispersion=0.9:columns=200:update-method=map:interleave=false",
	"buffer:update-fraction=0.5:update-dispersion=0.9:columns=200:update-method=subdata:interleave=false",
	"buffer:update-fraction=0.5:update-dispersion=0.9:columns=200:update-method=map:interleave=true",
	"ideas:speed=duration",
	"jellyfish",
	"terrain",
	"shadow",
	"refract",
	"conditionals:vertex-steps=0:fragment-steps=0",
	"conditionals:vertex-steps=0:fragment-steps=5",
	"conditionals:vertex-steps=5:fragment-steps=0",
	"function:fragment-steps=5:fragment-complexity=low",
	"function:fragment-steps=5:fragment-complexity=medium",
	"loop:vertex-steps=5:fragment-steps=5:fragment-loop=false",
	"loop:vertex-steps=5:fragment-steps=5:fragment-uniform=false",
	"loop:vertex-steps=5:fragment-steps=5:fragment-uniform=true",
}

var vkmarkDefaultBenchmarks = []string{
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
}

type markSceneResult struct {
	Scene       string  `json:"scene"`
	FPS         int     `json:"fps"`
	FrameTimeMs float64 `json:"frame_time_ms"`
}

type markRunResult struct {
	Suite    string            `json:"suite"`
	Side     string            `json:"side"`
	Device   string            `json:"device"`
	Score    int               `json:"score"`
	Scenes   []markSceneResult `json:"scenes"`
	Warnings []string          `json:"warnings,omitempty"`
}

type gfxmarkArtifacts struct {
	glmark2Android   string
	glmark2Linux     string
	vkmarkAndroid    string
	vkmarkLinux      string
	offscreenAndroid string
	offscreenLinux   string
	glmark2DataTar   string
	vkmarkDataTar    string
	androidLibcxx    string
}

type gfxmarkRunner struct {
	t         *tool
	d         *device
	artifacts gfxmarkArtifacts
	docker    *dockerTunnel
	suite     string
	size      string
	duration  int
	frameEnd  string
	rounds    int
}

// runGfxMark builds pinned official glmark2 and/or vkmark targets through Bazel and runs them
// natively on Android and inside a Rosetta display container, alternating order across rounds.
func runGfxMark(t *tool, arguments []string) error {
	set := t.flags("[-suite all|glmark2|vkmark] [-size 800x600] [-duration 5] [-frame-end default|finish] [-rounds 1]")
	suite := set.String("suite", "all", "benchmark suite: all, glmark2, or vkmark")
	size := set.String("size", "800x600", "offscreen render resolution WxH")
	duration := set.Int("duration", 5, "per-scene duration in seconds (10 = upstream default)")
	frameEnd := set.String("frame-end", "default", "glmark2 --frame-end mode: default or finish")
	rounds := set.Int("rounds", 1, "alternating rounds (odd rounds run guest first)")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if !slices.Contains([]string{"all", "glmark2", "vkmark"}, *suite) {
		return fmt.Errorf("-suite must be all, glmark2, or vkmark")
	}
	if !slices.Contains([]string{"default", "finish"}, *frameEnd) {
		return fmt.Errorf("-frame-end must be default or finish")
	}
	if *duration < 1 || *rounds < 1 {
		return fmt.Errorf("-duration and -rounds must be >= 1")
	}

	r := &gfxmarkRunner{
		t:        t,
		suite:    *suite,
		size:     *size,
		duration: *duration,
		frameEnd: *frameEnd,
		rounds:   *rounds,
	}
	if err := r.buildArtifacts(); err != nil {
		return err
	}
	var err error
	if r.d, err = t.open(); err != nil {
		return err
	}
	defer r.d.close()

	if err := r.prepareDevice(); err != nil {
		return err
	}
	if r.docker, err = startDockerTunnel(t.cli(), t.serial); err != nil {
		return err
	}
	defer r.docker.close()
	if err := r.importImage(); err != nil {
		return err
	}

	suites := []string{"glmark2", "vkmark"}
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
				fmt.Fprintf(os.Stderr, "gfxmark [%s] round %d %s (size=%s, duration=%ds)...\n",
					s, round, side, r.size, r.duration)
				res, err := r.runOne(s, side, round)
				if err != nil {
					return fmt.Errorf("%s round %d %s: %w", s, round, side, err)
				}
				allResults[s][side] = append(allResults[s][side], res)
				fmt.Fprintf(os.Stderr, "gfxmark [%s] round %d %s -> Score %d (%d scenes, %s)\n",
					s, round, side, res.Score, len(res.Scenes), res.Device)
			}
		}
		sections = append(sections, summarizeGfxMark(s, allResults[s]["native"], allResults[s]["guest"]))
	}

	if err := writeJSON(filepath.Join(t.report, "results.json"), allResults); err != nil {
		return err
	}
	summary := strings.Join(sections, "\n\n")
	fmt.Println(summary)
	return os.WriteFile(filepath.Join(t.report, "summary.txt"), []byte(summary+"\n"), 0o644)
}

func (r *gfxmarkRunner) buildArtifacts() error {
	targets := []string{targetAndroidLibcxx}
	if r.suite == "all" || r.suite == "glmark2" {
		targets = append(targets, targetGlmark2Android, targetGlmark2Linux, targetGlmark2DataTar)
	}
	if r.suite == "all" || r.suite == "vkmark" {
		targets = append(targets,
			targetVkmarkAndroid, targetVkmarkLinux,
			targetOffscreenAndroid, targetOffscreenLinux,
			targetVkmarkDataTar,
		)
	}
	outputs, _, err := r.t.bazelBuildOutputs("", targets...)
	if err != nil {
		return fmt.Errorf("build gfxmark Bazel targets: %w", err)
	}
	if r.artifacts.androidLibcxx, err = firstTargetOutput(outputs, targetAndroidLibcxx); err != nil {
		return err
	}
	if r.suite == "all" || r.suite == "glmark2" {
		if r.artifacts.glmark2Android, err = firstTargetOutput(outputs, targetGlmark2Android); err != nil {
			return err
		}
		if r.artifacts.glmark2Linux, err = firstTargetOutput(outputs, targetGlmark2Linux); err != nil {
			return err
		}
		if r.artifacts.glmark2DataTar, err = firstTargetOutput(outputs, targetGlmark2DataTar); err != nil {
			return err
		}
	}
	if r.suite == "all" || r.suite == "vkmark" {
		if r.artifacts.vkmarkAndroid, err = firstTargetOutput(outputs, targetVkmarkAndroid); err != nil {
			return err
		}
		if r.artifacts.vkmarkLinux, err = firstTargetOutput(outputs, targetVkmarkLinux); err != nil {
			return err
		}
		if r.artifacts.offscreenAndroid, err = firstTargetOutput(outputs, targetOffscreenAndroid); err != nil {
			return err
		}
		if r.artifacts.offscreenLinux, err = firstTargetOutput(outputs, targetOffscreenLinux); err != nil {
			return err
		}
		if r.artifacts.vkmarkDataTar, err = firstTargetOutput(outputs, targetVkmarkDataTar); err != nil {
			return err
		}
	}
	return nil
}

func (r *gfxmarkRunner) prepareDevice() error {
	out, err := r.d.shell("dumpsys", "power")
	if err == nil && !strings.Contains(out, "mWakefulness=Awake") {
		_, _ = r.d.shell("input", "keyevent", "KEYCODE_WAKEUP")
		_, _ = r.d.shell("wm", "dismiss-keyguard")
		time.Sleep(400 * time.Millisecond)
	}
	if _, err := r.d.shell("am", "start", "-W", "-n", appPackage+"/"+appPackage+".MainActivity"); err != nil {
		return err
	}
	if _, err := r.d.shell("mkdir", "-p", r.d.path("ws"), r.d.path("glmark2-data"), r.d.path("vkmark-data")); err != nil {
		return err
	}
	if err := r.d.push(r.artifacts.androidLibcxx, "libc++_shared.so"); err != nil {
		return err
	}
	var chmodPaths []string
	if r.suite == "all" || r.suite == "glmark2" {
		if err := r.d.push(r.artifacts.glmark2Android, "glmark2-es2-null"); err != nil {
			return err
		}
		chmodPaths = append(chmodPaths, r.d.path("glmark2-es2-null"))
		if err := r.pushAndExtractTar(r.artifacts.glmark2DataTar, "glmark2_data.tar", "glmark2-data"); err != nil {
			return err
		}
	}
	if r.suite == "all" || r.suite == "vkmark" {
		if err := r.d.push(r.artifacts.vkmarkAndroid, "vkmark"); err != nil {
			return err
		}
		if err := r.d.push(r.artifacts.offscreenAndroid, "ws/offscreen.so"); err != nil {
			return err
		}
		chmodPaths = append(chmodPaths, r.d.path("vkmark"), r.d.path("ws/offscreen.so"))
		if err := r.pushAndExtractTar(r.artifacts.vkmarkDataTar, "vkmark_data.tar", "vkmark-data"); err != nil {
			return err
		}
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
		"device":     r.t.serial,
		"model":      model,
		"soc":        soc,
		"sdk":        sdk,
		"git_commit": strings.TrimSpace(string(commit)),
		"apk_sha256": installed,
		"debuggable": strings.Contains(dump, "DEBUGGABLE"),
		"suite":      r.suite,
		"size":       r.size,
		"duration":   r.duration,
		"frame_end":  r.frameEnd,
		"rounds":     r.rounds,
		"mask":       r.t.mask,
	})
}

func (r *gfxmarkRunner) pushAndExtractTar(localTar, remoteTar, destSubdir string) error {
	if err := r.d.push(localTar, remoteTar); err != nil {
		return err
	}
	if _, err := r.d.shell("tar", "-xf", r.d.path(remoteTar), "-C", r.d.path(destSubdir)); err != nil {
		return fmt.Errorf("extract %s on device: %w", remoteTar, err)
	}
	_, _ = r.d.shell("rm", "-f", r.d.path(remoteTar))
	return nil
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
	libDir := filepath.Dir(libcPath)

	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	arch := &rootfsArchive{writer: tw, uid: 0, gid: 0}
	if err := arch.directories("bin", "etc", "lib", "lib/aarch64-linux-gnu", "lib64",
		"proc", "sys", "dev", "tmp", "mnt", "usr", "usr/lib", "usr/lib/vkmark",
		"usr/share", "usr/share/glmark2", "usr/share/vkmark"); err != nil {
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
		src := filepath.Join(libDir, entry.Name())
		if err := arch.copy("lib/"+entry.Name(), src, 0o755); err != nil {
			return err
		}
		if err := arch.symlink("lib/aarch64-linux-gnu/"+entry.Name(), "../"+entry.Name()); err != nil {
			return err
		}
	}
	if err := arch.copy("bin/busybox", busyboxPath, 0o755); err != nil {
		return err
	}
	for _, applet := range []string{"sh", "sleep", "rm", "cat", "ls"} {
		if err := arch.symlink("bin/"+applet, "busybox"); err != nil {
			return err
		}
	}
	if r.suite == "all" || r.suite == "glmark2" {
		if err := arch.copy("bin/glmark2-es2-null", r.artifacts.glmark2Linux, 0o755); err != nil {
			return err
		}
		if err := copyTarIntoArchive(arch, r.artifacts.glmark2DataTar, "usr/share/glmark2"); err != nil {
			return err
		}
	}
	if r.suite == "all" || r.suite == "vkmark" {
		if err := arch.copy("bin/vkmark", r.artifacts.vkmarkLinux, 0o755); err != nil {
			return err
		}
		if err := arch.copy("usr/lib/vkmark/offscreen.so", r.artifacts.offscreenLinux, 0o755); err != nil {
			return err
		}
		if err := copyTarIntoArchive(arch, r.artifacts.vkmarkDataTar, "usr/share/vkmark"); err != nil {
			return err
		}
	}
	if err := tw.Close(); err != nil {
		return err
	}
	return r.docker.importImage(gfxmarkImageRepo, gfxmarkImageTag, buf.Bytes())
}

func copyTarIntoArchive(arch *rootfsArchive, tarPath, prefix string) error {
	f, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open data tar %s: %w", tarPath, err)
	}
	defer func() { _ = f.Close() }()

	createdDirs := map[string]bool{prefix: true}
	ensureParentDirs := func(dst string) error {
		dir := path.Dir(dst)
		var missing []string
		for dir != "." && dir != "/" && !createdDirs[dir] {
			missing = append(missing, dir)
			dir = path.Dir(dir)
		}
		slices.Reverse(missing)
		for _, d := range missing {
			if err := arch.directories(d); err != nil {
				return err
			}
			createdDirs[d] = true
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
		if name == "" || name == "." || strings.HasPrefix(name, "..") {
			continue
		}
		dst := prefix + "/" + name
		if hdr.Typeflag == tar.TypeDir {
			if !createdDirs[dst] {
				if err := ensureParentDirs(dst); err != nil {
					return err
				}
				if err := arch.directories(dst); err != nil {
					return err
				}
				createdDirs[dst] = true
			}
			continue
		}
		if hdr.Typeflag != tar.TypeReg {
			continue
		}
		if err := ensureParentDirs(dst); err != nil {
			return err
		}
		data, err := io.ReadAll(tr)
		if err != nil {
			return fmt.Errorf("read entry %s from %s: %w", hdr.Name, tarPath, err)
		}
		if err := arch.file(dst, data, 0o644); err != nil {
			return err
		}
	}
}

func (r *gfxmarkRunner) buildCommand(suite, side string) []string {
	var bin, dataDir, wsDir string
	if side == "native" {
		if suite == "glmark2" {
			bin = r.d.path("glmark2-es2-null")
			dataDir = r.d.path("glmark2-data")
		} else {
			bin = r.d.path("vkmark")
			dataDir = r.d.path("vkmark-data")
			wsDir = r.d.path("ws")
		}
	} else {
		if suite == "glmark2" {
			bin = "/bin/glmark2-es2-null"
			dataDir = "/usr/share/glmark2"
		} else {
			bin = "/bin/vkmark"
			dataDir = "/usr/share/vkmark"
			wsDir = "/usr/lib/vkmark"
		}
	}

	if suite == "glmark2" {
		args := []string{bin, "--off-screen", "--size", r.size, "--data-path", dataDir}
		if r.frameEnd != "default" {
			args = append(args, "--frame-end", r.frameEnd)
		}
		if r.duration != 10 {
			args = append(args, "-b", fmt.Sprintf(":duration=%d.0", r.duration))
			for _, bench := range glmark2DefaultBenchmarks {
				args = append(args, "-b", bench)
			}
		}
		return args
	}

	args := []string{bin, "--winsys-dir", wsDir, "--winsys", "offscreen", "--data-dir", dataDir, "--size", r.size}
	if r.duration != 10 {
		args = append(args, "-b", fmt.Sprintf(":duration=%d.0", r.duration))
		for _, bench := range vkmarkDefaultBenchmarks {
			args = append(args, "-b", bench)
		}
	}
	return args
}

func (r *gfxmarkRunner) runOne(suite, side string, round int) (markRunResult, error) {
	argv := r.buildCommand(suite, side)
	var stdout, stderr string
	if side == "native" {
		nativeCmd := append([]string{"env", "LD_LIBRARY_PATH=" + r.d.dir}, argv...)
		var outBuf, errBuf bytes.Buffer
		code, err := r.d.run(r.t.taskset(nativeCmd), &outBuf, &errBuf)
		stdout, stderr = outBuf.String(), errBuf.String()
		if err != nil {
			return markRunResult{}, err
		}
		if code != 0 {
			return markRunResult{}, fmt.Errorf("exit %d\nstdout:\n%s\nstderr:\n%s", code, stdout, stderr)
		}
	} else {
		env := []string{
			"GFXSTREAM_TRANSPORT=virtio-gpu-pipe",
			"LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib:/mnt/asl/opt/graphics/lib/private:/mnt/asl/opt/graphics/lib/xta64",
		}
		id, err := r.docker.createContainer(gfxmarkImageRef, argv, map[string]string{
			"dev.rosetta.display": "true",
		}, env)
		if err != nil {
			return markRunResult{}, err
		}
		defer r.docker.removeContainer(id)
		if err := r.docker.startContainer(id); err != nil {
			return markRunResult{}, err
		}
		timeout := time.Duration(max(r.duration*45, 180)) * time.Second
		code, waitErr := r.docker.waitContainer(id, timeout)
		var logErr error
		stdout, stderr, logErr = r.docker.containerLogs(id)
		if logErr != nil {
			return markRunResult{}, logErr
		}
		if waitErr != nil {
			return markRunResult{}, waitErr
		}
		if code != 0 {
			return markRunResult{}, fmt.Errorf("container exit %d\nstdout:\n%s\nstderr:\n%s", code, stdout, stderr)
		}
	}

	logPath := filepath.Join(r.t.report, fmt.Sprintf("%s-%s-round%d.log", suite, side, round))
	combined := stdout
	if strings.TrimSpace(stderr) != "" {
		combined += "\n--- stderr ---\n" + stderr
	}
	if err := os.WriteFile(logPath, []byte(combined), 0o644); err != nil {
		return markRunResult{}, err
	}
	return parseMarkOutput(suite, side, stdout, stderr)
}

func parseMarkOutput(suite, side, stdout, stderr string) (markRunResult, error) {
	res := markRunResult{Suite: suite, Side: side}
	for _, raw := range strings.Split(stdout, "\n") {
		line := strings.TrimSpace(raw)
		if m := reGLRender.FindStringSubmatch(line); m != nil {
			res.Device = strings.TrimSpace(m[1])
		}
		if m := reVKDevice.FindStringSubmatch(line); m != nil {
			res.Device = strings.TrimSpace(m[1])
		}
		if m := reMarkScene.FindStringSubmatch(line); m != nil {
			fps, _ := strconv.Atoi(m[2])
			ft, _ := strconv.ParseFloat(m[3], 64)
			res.Scenes = append(res.Scenes, markSceneResult{
				Scene:       normalizeSceneName(m[1]),
				FPS:         fps,
				FrameTimeMs: ft,
			})
		}
		if m := reMarkScore.FindStringSubmatch(line); m != nil {
			res.Score, _ = strconv.Atoi(m[2])
		}
	}
	for _, raw := range strings.Split(stderr, "\n") {
		line := strings.TrimSpace(raw)
		if strings.HasPrefix(line, "Warning:") || strings.HasPrefix(line, "Error:") {
			res.Warnings = append(res.Warnings, line)
		}
	}
	if res.Score == 0 || len(res.Scenes) == 0 {
		return res, fmt.Errorf("incomplete %s output (score=%d, scenes=%d)", suite, res.Score, len(res.Scenes))
	}
	return res, nil
}

func normalizeSceneName(raw string) string {
	// Collapse redundant internal whitespace so native and guest labels align reliably.
	return strings.Join(strings.Fields(raw), " ")
}

func medianInt(vals []int) int {
	if len(vals) == 0 {
		return 0
	}
	cp := slices.Clone(vals)
	slices.Sort(cp)
	mid := len(cp) / 2
	if len(cp)%2 == 0 {
		return (cp[mid-1] + cp[mid] + 1) / 2
	}
	return cp[mid]
}

func summarizeGfxMark(suite string, nativeRuns, guestRuns []markRunResult) string {
	var b strings.Builder
	fmt.Fprintf(&b, "## %s (native vs guest, %d round(s) median)\n\n", suite, len(nativeRuns))
	if len(nativeRuns) > 0 && len(guestRuns) > 0 {
		fmt.Fprintf(&b, "- Native device: `%s`\n", nativeRuns[0].Device)
		fmt.Fprintf(&b, "- Guest device: `%s`\n", guestRuns[0].Device)
		if len(guestRuns[0].Warnings) > 0 {
			fmt.Fprintf(&b, "- Guest warnings: `%s`\n", strings.Join(guestRuns[0].Warnings, "; "))
		}
		b.WriteString("\n")
	}
	b.WriteString("| Scene | Native FPS | Guest FPS | Guest / Native |\n")
	b.WriteString("|---|---:|---:|---:|\n")

	var sceneOrder []string
	nativeByScene := map[string][]int{}
	guestByScene := map[string][]int{}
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
	for _, name := range sceneOrder {
		n := medianInt(nativeByScene[name])
		g := medianInt(guestByScene[name])
		pct := "-"
		if n > 0 {
			pct = fmt.Sprintf("%.1f%%", float64(g)*100.0/float64(n))
		}
		fmt.Fprintf(&b, "| `%s` | %d | %d | %s |\n", name, n, g, pct)
	}
	var nativeScores, guestScores []int
	for _, run := range nativeRuns {
		nativeScores = append(nativeScores, run.Score)
	}
	for _, run := range guestRuns {
		guestScores = append(guestScores, run.Score)
	}
	ns, gs := medianInt(nativeScores), medianInt(guestScores)
	scorePct := "-"
	if ns > 0 {
		scorePct = fmt.Sprintf("%.1f%%", float64(gs)*100.0/float64(ns))
	}
	fmt.Fprintf(&b, "| **%s Score** | **%d** | **%d** | **%s** |\n", suite, ns, gs, scorePct)
	return b.String()
}
