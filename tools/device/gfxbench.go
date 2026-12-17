package main

import (
	"archive/tar"
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	gfxbenchImageRepo   = "rosetta-gfxbench"
	gfxbenchImageTag    = "latest"
	gfxbenchImageRef    = gfxbenchImageRepo + ":" + gfxbenchImageTag
	gfxbenchDefaultCtx  = 48
	maxDockerFrameBytes = 16 * 1024 * 1024
)

var (
	reAslLayer    = regexp.MustCompile(`AslLayer-\d+`)
	reAslFallback = regexp.MustCompile(`AslFallback`)
	reEglMtrack   = regexp.MustCompile(`EGL mtrack\s+(\d+)`)
)

type gfxbenchRunner struct {
	t          *tool
	d          *device
	guestELF   string
	androidELF string
	docker     *dockerTunnel
	image      string
	container  string
	kmsFrames  int
	frames     int
	contexts   int
}

// runGfxBench executes the graphics benchmark suite on native Android and in a Rosetta display
// container, auditing SurfaceFlinger direct scanout layers and :employee EGL mtrack retention.
func runGfxBench(t *tool, arguments []string) error {
	set := t.flags("[-apk APK] [-rounds 1] [-frames 60] [-kms-frames 200] [-contexts 48] [-image IMG] [-container ID] [-desktop phosh|plasma]")
	apk := set.String("apk", "", "install this APK before running (does not clear data)")
	rounds := set.Int("rounds", 1, "number of benchmark rounds; odd rounds run guest first")
	frames := set.Int("frames", 60, "frame count for batch/pipe/desktop-gl benchmarks")
	kmsFrames := set.Int("kms-frames", 200, "frame count for kms_scanout_* benchmarks")
	contexts := set.Int("contexts", gfxbenchDefaultCtx, "concurrent independent contexts for context_capacity")
	image := set.String("image", "", "reuse this existing container image instead of importing the minimal gfxbench image")
	container := set.String("container", "", "reuse this already-running display container ID for kms_scanout_*")
	desktop := set.String("desktop", "", "optional running desktop health audit: phosh or plasma")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if *rounds < 1 {
		return fmt.Errorf("-rounds must be >= 1")
	}

	r := &gfxbenchRunner{
		t:         t,
		image:     *image,
		container: *container,
		kmsFrames: *kmsFrames,
		frames:    *frames,
		contexts:  *contexts,
	}
	if err := r.buildBinaries(); err != nil {
		return err
	}
	var err error
	if r.d, err = t.open(); err != nil {
		return err
	}
	defer r.d.close()

	identity, err := r.prepare(t.path(*apk), *apk != "")
	if err != nil {
		return err
	}
	identity["rounds"] = *rounds
	identity["frames"] = *frames
	identity["kms_frames"] = *kmsFrames
	identity["contexts"] = *contexts
	if err := writeJSON(filepath.Join(t.report, "identity.json"), identity); err != nil {
		return err
	}

	if r.docker, err = startDockerTunnel(t.cli(), t.serial); err != nil {
		return err
	}
	defer r.docker.close()

	if r.image == "" {
		if err := r.importMinimalImage(); err != nil {
			return err
		}
		r.image = gfxbenchImageRef
	}

	var allTables []string
	var lastGuestPath string
	for round := range *rounds {
		sides := []string{"native", "guest"}
		if round%2 == 1 {
			slices.Reverse(sides)
		}
		paths := map[string]string{}
		for _, side := range sides {
			var lines []string
			if side == "native" {
				lines, err = r.runNativeCore()
			} else {
				lines, err = r.runGuestSuite()
			}
			if err != nil {
				return fmt.Errorf("round %d %s: %w", round, side, err)
			}
			outPath := filepath.Join(t.report, fmt.Sprintf("%s-%d.jsonl", side, round))
			if err := os.WriteFile(outPath, []byte(strings.Join(lines, "\n")+"\n"), 0o644); err != nil {
				return err
			}
			paths[side] = outPath
			fmt.Fprintf(os.Stderr, "gfxbench round %d %s -> %s (%d records)\n", round, side, outPath, len(lines))
		}
		lastGuestPath = paths["guest"]
		table, err := summarizeNativeVsGuest(paths["native"], paths["guest"])
		if err != nil {
			return err
		}
		allTables = append(allTables, fmt.Sprintf("## round %d (native vs guest)\n\n%s", round, table))
	}

	if *desktop != "" {
		audit := r.auditDesktop(*desktop)
		if err := writeJSON(filepath.Join(t.report, "desktop-audit.json"), audit); err != nil {
			return err
		}
		allTables = append(allTables, fmt.Sprintf("## desktop audit (%s)\n\n%s", *desktop, audit.summary()))
	}

	summary := strings.Join(allTables, "\n\n")
	fmt.Println(summary)
	fmt.Fprintf(os.Stderr, "gfxbench guest jsonl: %s\n", lastGuestPath)
	return os.WriteFile(filepath.Join(t.report, "summary.txt"), []byte(summary+"\n"), 0o644)
}

func (r *gfxbenchRunner) buildBinaries() error {
	outputs, _, err := r.t.bazelBuildOutputs(
		"",
		"//tests/bench/gfxbench:gfxbench",
		"//tests/bench/gfxbench:gfxbench_android",
	)
	if err != nil {
		return err
	}
	if r.guestELF, err = firstTargetOutput(outputs, "//tests/bench/gfxbench:gfxbench"); err != nil {
		return err
	}
	if r.androidELF, err = firstTargetOutput(outputs, "//tests/bench/gfxbench:gfxbench_android"); err != nil {
		return err
	}
	return nil
}

func (r *gfxbenchRunner) prepare(apk string, install bool) (map[string]any, error) {
	if install {
		if _, err := r.d.output("install", "-r", apk); err != nil {
			return nil, err
		}
	}
	r.ensureScreenAwake()
	if _, err := r.d.shell("am", "start", "-W", "-n", appPackage+"/"+appPackage+".MainActivity"); err != nil {
		return nil, err
	}
	if err := r.d.push(r.androidELF, "gfxbench_android"); err != nil {
		return nil, err
	}
	installed, err := r.d.installed(appPackage)
	if err != nil {
		return nil, err
	}
	guestDigest, _ := fileDigest(r.guestELF)
	androidDigest, _ := fileDigest(r.androidELF)
	model, _ := r.d.shell("getprop", "ro.product.model")
	soc, _ := r.d.shell("getprop", "ro.soc.model")
	sdk, _ := r.d.shell("getprop", "ro.build.version.sdk")
	dump, _ := r.d.shell("dumpsys", "package", appPackage)
	commit, _ := exec.Command("git", "-C", r.t.root, "rev-parse", "HEAD").Output()
	return map[string]any{
		"device":         r.t.serial,
		"model":          model,
		"soc":            soc,
		"sdk":            sdk,
		"git_commit":     strings.TrimSpace(string(commit)),
		"apk_sha256":     installed,
		"debuggable":     strings.Contains(dump, "DEBUGGABLE"),
		"guest_sha256":   guestDigest,
		"android_sha256": androidDigest,
	}, nil
}

func (r *gfxbenchRunner) ensureScreenAwake() {
	out, err := r.d.shell("dumpsys", "power")
	if err == nil && !strings.Contains(out, "mWakefulness=Awake") {
		_, _ = r.d.shell("input", "keyevent", "KEYCODE_WAKEUP")
		_, _ = r.d.shell("wm", "dismiss-keyguard")
		time.Sleep(400 * time.Millisecond)
	}
}

func (r *gfxbenchRunner) runNativeCore() ([]string, error) {
	argv := r.t.taskset([]string{
		r.d.path("gfxbench_android"),
		"--suite", "core",
		"--contexts", strconv.Itoa(r.contexts),
		"--frames", strconv.Itoa(r.frames),
	})
	var stdout, stderr bytes.Buffer
	_, err := r.d.run(argv, &stdout, &stderr)
	if err != nil {
		return nil, err
	}
	lines := extractGfxJSONL(stdout.String())
	if len(lines) == 0 {
		return nil, fmt.Errorf("native gfxbench produced no JSONL records; stderr=%s", stderr.String())
	}
	return lines, nil
}

func (r *gfxbenchRunner) importMinimalImage() error {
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
	if err := arch.directories("bin", "etc", "lib", "lib/aarch64-linux-gnu", "lib64", "proc", "sys", "dev", "tmp", "mnt"); err != nil {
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
		if err := arch.copy("lib/"+entry.Name(), src); err != nil {
			return err
		}
		if err := arch.symlink("lib/aarch64-linux-gnu/"+entry.Name(), "../"+entry.Name()); err != nil {
			return err
		}
	}
	if err := arch.copy("bin/busybox", busyboxPath); err != nil {
		return err
	}
	for _, applet := range []string{"sh", "sleep", "touch", "rm", "cat", "ls"} {
		if err := arch.symlink("bin/"+applet, "busybox"); err != nil {
			return err
		}
	}
	if err := arch.copy("bin/gfxbench", r.guestELF); err != nil {
		return err
	}
	if err := tw.Close(); err != nil {
		return err
	}
	return r.docker.importImage(gfxbenchImageRepo, gfxbenchImageTag, buf.Bytes())
}

func (r *gfxbenchRunner) runGuestSuite() ([]string, error) {
	// 1. Run headless core + desktop_gl_mobileglues cases in a dedicated display container.
	coreArgs := []string{
		"/bin/gfxbench",
		"--suite", "core",
		"--contexts", strconv.Itoa(r.contexts),
		"--frames", strconv.Itoa(r.frames),
	}
	coreOut, coreErr, err := r.runOneShotContainer("core", coreArgs)
	if err != nil && len(extractGfxJSONL(coreOut)) == 0 {
		return nil, fmt.Errorf("guest core suite failed: %w\nstderr: %s", err, coreErr)
	}
	lines := extractGfxJSONL(coreOut)

	mgArgs := []string{
		"/bin/gfxbench",
		"--suite", "case:desktop_gl_mobileglues",
		"--frames", strconv.Itoa(r.frames),
	}
	mgOut, mgErr, err := r.runOneShotContainer("desktop-gl", mgArgs)
	if err != nil && len(extractGfxJSONL(mgOut)) == 0 {
		return nil, fmt.Errorf("guest desktop_gl_mobileglues failed: %w\nstderr: %s", err, mgErr)
	}
	lines = append(lines, extractGfxJSONL(mgOut)...)

	pbsArgs := []string{
		"/bin/gfxbench",
		"--suite", "case:persistent_buffer_storage",
		"--frames", strconv.Itoa(r.frames),
	}
	pbsOut, pbsErr, err := r.runOneShotContainer("persistent-buf", pbsArgs)
	if err != nil && len(extractGfxJSONL(pbsOut)) == 0 {
		return nil, fmt.Errorf("guest persistent_buffer_storage failed: %w\nstderr: %s", err, pbsErr)
	}
	if strings.TrimSpace(pbsErr) != "" {
		fmt.Fprintf(os.Stderr, "%s\n", strings.TrimSpace(pbsErr))
	}
	lines = append(lines, extractGfxJSONL(pbsOut)...)

	// 2. Run KMS scanout cases + 8x EGL mtrack leak audit inside an attached foreground display container.
	kmsLines, err := r.runAttachedKmsAndLeakAudit()
	if err != nil {
		return nil, err
	}
	lines = append(lines, kmsLines...)
	return lines, nil
}

func (r *gfxbenchRunner) runOneShotContainer(tag string, cmd []string) (string, string, error) {
	id, err := r.docker.createContainer(r.image, cmd, map[string]string{
		"dev.asl.display": "true",
	}, nil)
	if err != nil {
		return "", "", fmt.Errorf("create %s container: %w", tag, err)
	}
	defer r.docker.removeContainer(id)
	if err := r.docker.startContainer(id); err != nil {
		return "", "", fmt.Errorf("start %s container: %w", tag, err)
	}
	exitCode, err := r.docker.waitContainer(id, 3*time.Minute)
	stdout, stderr, logErr := r.docker.containerLogs(id)
	if logErr != nil {
		return stdout, stderr, logErr
	}
	if err != nil {
		return stdout, stderr, err
	}
	if exitCode != 0 {
		return stdout, stderr, fmt.Errorf("container %s exited with status %d", tag, exitCode)
	}
	return stdout, stderr, nil
}

func (r *gfxbenchRunner) runAttachedKmsAndLeakAudit() ([]string, error) {
	cid := r.container
	gfxBin := "/bin/gfxbench"
	if cid == "" {
		var err error
		cid, err = r.docker.createContainer(r.image, []string{"/bin/sh", "-c", "sleep 600"}, map[string]string{
			"dev.asl.display": "true",
		}, nil)
		if err != nil {
			return nil, fmt.Errorf("create kms container: %w", err)
		}
		defer r.docker.removeContainer(cid)
		if err := r.docker.startContainer(cid); err != nil {
			return nil, fmt.Errorf("start kms container: %w", err)
		}
	} else {
		// Copy latest gfxbench ELF into reused container's /tmp and remove it on exit.
		if err := r.copyGfxbenchIntoContainer(cid, "/tmp"); err != nil {
			return nil, err
		}
		gfxBin = "/tmp/gfxbench"
		defer func() {
			_, _, _ = r.docker.execContainer(cid, []string{"/bin/rm", "-f", gfxBin}, 15*time.Second)
		}()
	}

	r.ensureScreenAwake()
	if err := r.attachDisplayActivity(cid); err != nil {
		return nil, err
	}
	defer r.closeDisplayActivity()
	if err := r.waitForDisplaySurfaceAttached(12 * time.Second); err != nil {
		return nil, err
	}

	var lines []string
	for _, caseName := range []string{"kms_scanout_xrgb8888", "kms_scanout_abgr8888"} {
		line, err := r.execKmsCaseWithSFAudit(cid, gfxBin, caseName)
		if err != nil {
			return nil, err
		}
		lines = append(lines, line)
	}

	// Measure :employee EGL mtrack delta across 8 create/draw/destroy cycles (after 1 warmup cycle).
	if _, _, err := r.docker.execContainer(cid, []string{gfxBin, "--suite", "leak-cycles", "--leak-cycles", "1"}, 60*time.Second); err != nil {
		return nil, fmt.Errorf("leak warmup cycle: %w", err)
	}
	time.Sleep(500 * time.Millisecond)
	beforeKiB, err := r.sampleEmployeeEglMtrackKiB()
	if err != nil {
		return nil, err
	}
	if _, _, err := r.docker.execContainer(cid, []string{gfxBin, "--suite", "leak-cycles", "--leak-cycles", "8"}, 120*time.Second); err != nil {
		return nil, fmt.Errorf("8x leak cycles: %w", err)
	}
	time.Sleep(1000 * time.Millisecond)
	afterKiB, err := r.sampleEmployeeEglMtrackKiB()
	if err != nil {
		return nil, err
	}
	deltaKiB := afterKiB - beforeKiB
	leakRec := gfxRecord{
		Suite:           "gfx",
		Case:            "egl_mtrack_leak",
		OK:              deltaKiB <= gfxMaxMtrackLeakKiB,
		MtrackBeforeKiB: &beforeKiB,
		MtrackAfterKiB:  &afterKiB,
		MtrackDeltaKiB:  &deltaKiB,
	}
	raw, _ := json.Marshal(leakRec)
	lines = append(lines, string(raw))
	return lines, nil
}

func (r *gfxbenchRunner) copyGfxbenchIntoContainer(cid, dstDir string) error {
	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	arch := &rootfsArchive{writer: tw, uid: 0, gid: 0}
	if err := arch.copy("gfxbench", r.guestELF); err != nil {
		return err
	}
	if err := tw.Close(); err != nil {
		return err
	}
	return r.docker.putArchive(cid, dstDir, buf.Bytes())
}

func (r *gfxbenchRunner) attachDisplayActivity(containerID string) error {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	argv := apeArgv(r.t.cli(), "--device", r.t.serial, "display", "open", containerID, "--name", "gfxbench")
	out, err := exec.CommandContext(ctx, argv[0], argv[1:]...).CombinedOutput()
	if err != nil {
		return fmt.Errorf("devtools display open %s: %w (%s)", containerID, err, strings.TrimSpace(string(out)))
	}
	return nil
}

func (r *gfxbenchRunner) closeDisplayActivity() {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	argv := apeArgv(r.t.cli(), "--device", r.t.serial, "display", "close")
	_, _ = exec.CommandContext(ctx, argv[0], argv[1:]...).CombinedOutput()
}

func (r *gfxbenchRunner) waitForDisplaySurfaceAttached(timeout time.Duration) error {
	deadline := time.Now().Add(timeout)
	marker := "SurfaceView[" + appPackage + "/"
	for time.Now().Before(deadline) {
		out, err := r.d.shell("dumpsys", "SurfaceFlinger")
		if err == nil && strings.Contains(out, marker) {
			// Allow surfaceCreated -> DisplayTrade.attachSurface() IPC to finish.
			time.Sleep(600 * time.Millisecond)
			return nil
		}
		time.Sleep(250 * time.Millisecond)
	}
	return fmt.Errorf("timed out after %s waiting for %s to attach in SurfaceFlinger", timeout, marker)
}

func (r *gfxbenchRunner) execKmsCaseWithSFAudit(cid, gfxBin, caseName string) (string, error) {
	var (
		sfMu        sync.Mutex
		sfOnce      sync.Once
		sfWG        sync.WaitGroup
		layerMax    int
		fallbackMax int
		audited     bool
	)
	onStderrLine := func(line string) {
		if !strings.Contains(line, "KMS_ACTIVE "+caseName) {
			return
		}
		sfOnce.Do(func() {
			sfWG.Add(1)
			go func() {
				defer sfWG.Done()
				for range 3 {
					layers, fallbacks := r.sampleSurfaceFlingerLayers()
					sfMu.Lock()
					audited = true
					if layers > layerMax {
						layerMax = layers
					}
					if fallbacks > fallbackMax {
						fallbackMax = fallbacks
					}
					sfMu.Unlock()
					time.Sleep(150 * time.Millisecond)
				}
			}()
		})
	}

	stdout, stderr, execErr := r.docker.execContainerStream(
		cid,
		[]string{
			gfxBin,
			"--suite", "case:" + caseName,
			"--kms-frames", strconv.Itoa(r.kmsFrames),
		},
		120*time.Second,
		onStderrLine,
	)
	sfWG.Wait()

	lines := extractGfxJSONL(stdout)
	if len(lines) == 0 {
		if execErr != nil {
			return "", fmt.Errorf("%s produced no JSONL (stderr=%s): %w", caseName, stderr, execErr)
		}
		return "", fmt.Errorf("%s produced no JSONL (stderr=%s)", caseName, stderr)
	}
	var rec gfxRecord
	if uErr := json.Unmarshal([]byte(lines[0]), &rec); uErr != nil {
		return "", fmt.Errorf("%s invalid JSONL: %w", caseName, uErr)
	}
	if execErr != nil && rec.OK {
		rec.OK = false
		rec.Error = execErr.Error()
	}
	sfMu.Lock()
	wasAudited, lCount, fCount := audited, layerMax, fallbackMax
	sfMu.Unlock()
	if !wasAudited {
		lCount, fCount = r.sampleSurfaceFlingerLayers()
	}
	rec.SFAslLayer = &lCount
	rec.SFAslFallback = &fCount
	if lCount == 0 && fCount == 0 {
		rec.OK = false
		rec.Error = "surface_not_attached: SurfaceFlinger observed neither AslLayer-0 nor AslFallback"
	}
	merged, err := json.Marshal(rec)
	if err != nil {
		return "", err
	}
	return string(merged), nil
}

func (r *gfxbenchRunner) sampleSurfaceFlingerLayers() (layers, fallbacks int) {
	out, err := r.d.shell("dumpsys", "SurfaceFlinger")
	if err != nil {
		return 0, 0
	}
	return parseSurfaceFlingerLayers(out)
}

func parseSurfaceFlingerLayers(dump string) (layers, fallbacks int) {
	// Prefer the active HWC layers table so hidden/retained child SurfaceControls (such as an
	// invisible AslFallback slot kept after switching back to Tier 1 direct scanout) are not
	// miscounted as actively composited layers.
	lines := strings.Split(dump, "\n")
	hasHwcSection := false
	for _, line := range lines {
		if strings.Contains(line, "HWC layers:") {
			hasHwcSection = true
			break
		}
	}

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

func (r *gfxbenchRunner) sampleEmployeeEglMtrackKiB() (int64, error) {
	psOut, err := r.d.shell("ps", "-A", "-o", "PID,NAME")
	if err != nil {
		return 0, fmt.Errorf("ps employee processes: %w", err)
	}
	var total int64
	employees := 0
	matched := 0
	for _, line := range strings.Split(psOut, "\n") {
		fields := strings.Fields(line)
		if len(fields) < 2 || !strings.HasPrefix(fields[1], appPackage+":employee") {
			continue
		}
		employees++
		memOut, err := r.d.shell("dumpsys", "meminfo", fields[0])
		if err != nil {
			return 0, fmt.Errorf("dumpsys meminfo %s (%s): %w", fields[0], fields[1], err)
		}
		val, ok, err := parseEglMtrackKiB(memOut)
		if err != nil {
			return 0, fmt.Errorf("parse EGL mtrack for %s (%s): %w", fields[0], fields[1], err)
		}
		if ok {
			matched++
			total += val
		}
	}
	if employees == 0 {
		return 0, fmt.Errorf("no %s:employee processes found while sampling EGL mtrack", appPackage)
	}
	if matched == 0 {
		return 0, fmt.Errorf("none of %d %s:employee processes reported EGL mtrack in dumpsys meminfo", employees, appPackage)
	}
	return total, nil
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

func (r *gfxbenchRunner) auditDesktop(kind string) desktopAuditReport {
	layers, fallbacks := r.sampleSurfaceFlingerLayers()
	logOut, _ := r.d.shell("logcat", "-d", "-t", "500")
	topOut, _ := r.d.shell("top", "-b", "-n", "1")
	var snippet []string
	for _, line := range strings.Split(topOut, "\n") {
		if len(snippet) >= 12 {
			break
		}
		if strings.TrimSpace(line) != "" {
			snippet = append(snippet, line)
		}
	}
	return desktopAuditReport{
		Desktop:      kind,
		AslLayers:    layers,
		AslFallback:  fallbacks,
		BadAllocHits: strings.Count(logOut, "EGL_BAD_ALLOC"),
		NoFboHits:    strings.Count(logOut, "OffscreenQuickView has no fbo"),
		GlErr500Hits: strings.Count(logOut, "GL error 0x500"),
		TopSnippet:   snippet,
	}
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

// dockerTunnel runs `devtools docker --socket <sock>` and speaks Docker HTTP API over Unix socket.
type dockerTunnel struct {
	sock   string
	cmd    *exec.Cmd
	client *http.Client
}

func startDockerTunnel(cli, serial string) (*dockerTunnel, error) {
	sock := filepath.Join(os.TempDir(), fmt.Sprintf("rgfx-%d.sock", os.Getpid()))
	_ = os.Remove(sock)
	argv := apeArgv(cli, "--device", serial, "docker", "--socket", sock, "--context", "rosetta-gfxbench")
	cmd := exec.Command(argv[0], argv[1:]...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Start(); err != nil {
		return nil, fmt.Errorf("start devtools docker tunnel: %w", err)
	}

	transport := &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{Timeout: 5 * time.Second}).DialContext(ctx, "unix", sock)
		},
	}
	dt := &dockerTunnel{
		sock:   sock,
		cmd:    cmd,
		client: &http.Client{Transport: transport},
	}

	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		resp, err := dt.client.Get("http://docker/_ping")
		if err == nil {
			_, _ = io.Copy(io.Discard, resp.Body)
			_ = resp.Body.Close()
			if resp.StatusCode == http.StatusOK {
				return dt, nil
			}
		}
		time.Sleep(200 * time.Millisecond)
	}
	dt.close()
	return nil, fmt.Errorf("devtools docker tunnel did not become ready at %s: %s", sock, stderr.String())
}

func (dt *dockerTunnel) close() {
	if dt == nil {
		return
	}
	if dt.cmd != nil && dt.cmd.Process != nil {
		_ = dt.cmd.Process.Kill()
		_ = dt.cmd.Wait()
	}
	_ = os.Remove(dt.sock)
}

func (dt *dockerTunnel) doJSON(method, path string, body any, timeout time.Duration) ([]byte, int, error) {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	var reader io.Reader
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			return nil, 0, err
		}
		reader = bytes.NewReader(encoded)
	}
	req, err := http.NewRequestWithContext(ctx, method, "http://docker"+path, reader)
	if err != nil {
		return nil, 0, err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := dt.client.Do(req)
	if err != nil {
		return nil, 0, err
	}
	defer func() { _ = resp.Body.Close() }()
	data, err := io.ReadAll(resp.Body)
	return data, resp.StatusCode, err
}

func (dt *dockerTunnel) importImage(repo, tag string, tarBytes []byte) error {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()
	url := fmt.Sprintf("http://docker/images/create?fromSrc=-&repo=%s&tag=%s", repo, tag)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(tarBytes))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/x-tar")
	resp, err := dt.client.Do(req)
	if err != nil {
		return fmt.Errorf("docker image import: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != http.StatusOK || strings.Contains(string(body), `"error"`) {
		return fmt.Errorf("docker image import status=%d body=%s", resp.StatusCode, string(body))
	}
	return nil
}

func (dt *dockerTunnel) putArchive(cid, dstDir string, tarBytes []byte) error {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	url := fmt.Sprintf("http://docker/containers/%s/archive?path=%s", cid, dstDir)
	req, err := http.NewRequestWithContext(ctx, http.MethodPut, url, bytes.NewReader(tarBytes))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/x-tar")
	resp, err := dt.client.Do(req)
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("put archive status=%d body=%s", resp.StatusCode, string(body))
	}
	return nil
}

func (dt *dockerTunnel) createContainer(image string, cmd []string, labels map[string]string, env []string) (string, error) {
	payload := map[string]any{
		"Image":  image,
		"Cmd":    cmd,
		"Env":    env,
		"Labels": labels,
		"Tty":    false,
	}
	data, code, err := dt.doJSON(http.MethodPost, "/containers/create", payload, 30*time.Second)
	if err != nil {
		return "", err
	}
	if code != http.StatusCreated {
		return "", fmt.Errorf("create container status=%d body=%s", code, string(data))
	}
	var res struct {
		ID string `json:"Id"`
	}
	if err := json.Unmarshal(data, &res); err != nil || res.ID == "" {
		return "", fmt.Errorf("create container bad response: %s", string(data))
	}
	return res.ID, nil
}

func (dt *dockerTunnel) startContainer(cid string) error {
	data, code, err := dt.doJSON(http.MethodPost, "/containers/"+cid+"/start", nil, 30*time.Second)
	if err != nil {
		return err
	}
	if code != http.StatusNoContent && code != http.StatusNotModified {
		return fmt.Errorf("start container status=%d body=%s", code, string(data))
	}
	return nil
}

func (dt *dockerTunnel) waitContainer(cid string, timeout time.Duration) (int, error) {
	data, code, err := dt.doJSON(http.MethodPost, "/containers/"+cid+"/wait", nil, timeout)
	if err != nil {
		return -1, err
	}
	if code != http.StatusOK {
		return -1, fmt.Errorf("wait container status=%d body=%s", code, string(data))
	}
	var res struct {
		StatusCode int `json:"StatusCode"`
	}
	if err := json.Unmarshal(data, &res); err != nil {
		return -1, err
	}
	return res.StatusCode, nil
}

func (dt *dockerTunnel) containerLogs(cid string) (string, string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://docker/containers/"+cid+"/logs?stdout=1&stderr=1", nil)
	if err != nil {
		return "", "", err
	}
	resp, err := dt.client.Do(req)
	if err != nil {
		return "", "", err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return "", "", fmt.Errorf("container logs status=%d body=%s", resp.StatusCode, string(body))
	}
	return demuxDockerStream(resp.Body, nil)
}

func (dt *dockerTunnel) removeContainer(cid string) {
	_, _, _ = dt.doJSON(http.MethodDelete, "/containers/"+cid+"?force=1", nil, 15*time.Second)
}

func (dt *dockerTunnel) execContainer(cid string, cmd []string, timeout time.Duration) (string, string, error) {
	return dt.execContainerStream(cid, cmd, timeout, nil)
}

func (dt *dockerTunnel) execContainerStream(
	cid string,
	cmd []string,
	timeout time.Duration,
	onStderrLine func(string),
) (string, string, error) {
	createPayload := map[string]any{
		"AttachStdout": true,
		"AttachStderr": true,
		"Tty":          false,
		"Cmd":          cmd,
	}
	data, code, err := dt.doJSON(http.MethodPost, "/containers/"+cid+"/exec", createPayload, 15*time.Second)
	if err != nil {
		return "", "", err
	}
	if code != http.StatusCreated {
		return "", "", fmt.Errorf("exec create status=%d body=%s", code, string(data))
	}
	var created struct {
		ID string `json:"Id"`
	}
	if err := json.Unmarshal(data, &created); err != nil || created.ID == "" {
		return "", "", fmt.Errorf("exec create bad response: %s", string(data))
	}

	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	startBody, _ := json.Marshal(map[string]any{"Detach": false, "Tty": false})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://docker/exec/"+created.ID+"/start", bytes.NewReader(startBody))
	if err != nil {
		return "", "", err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := dt.client.Do(req)
	if err != nil {
		return "", "", err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return "", "", fmt.Errorf("exec start status=%d body=%s", resp.StatusCode, string(body))
	}
	stdout, stderr, err := demuxDockerStream(resp.Body, onStderrLine)
	if err != nil {
		return stdout, stderr, err
	}

	inspectData, iCode, iErr := dt.doJSON(http.MethodGet, "/exec/"+created.ID+"/json", nil, 15*time.Second)
	if iErr == nil && iCode == http.StatusOK {
		var status struct {
			ExitCode int `json:"ExitCode"`
		}
		if json.Unmarshal(inspectData, &status) == nil && status.ExitCode != 0 {
			return stdout, stderr, fmt.Errorf("exec exited with code %d", status.ExitCode)
		}
	}
	return stdout, stderr, nil
}

// demuxDockerStream parses Docker's 8-byte multiplexed stdout/stderr frame headers.
func demuxDockerStream(r io.Reader, onStderrLine func(string)) (string, string, error) {
	var stdout, stderr bytes.Buffer
	var stderrPending strings.Builder
	br := bufio.NewReader(r)
	hdr := make([]byte, 8)
	for {
		if _, err := io.ReadFull(br, hdr); err != nil {
			if err == io.EOF || err == io.ErrUnexpectedEOF {
				break
			}
			return stdout.String(), stderr.String(), err
		}
		streamType := hdr[0]
		if (streamType != 1 && streamType != 2) || hdr[1] != 0 || hdr[2] != 0 || hdr[3] != 0 {
			return stdout.String(), stderr.String(), fmt.Errorf("corrupt docker stream frame header: %x", hdr)
		}
		size := binary.BigEndian.Uint32(hdr[4:8])
		if size > maxDockerFrameBytes {
			return stdout.String(), stderr.String(), fmt.Errorf("docker stream frame size %d exceeds limit %d", size, maxDockerFrameBytes)
		}
		payload := make([]byte, size)
		if _, err := io.ReadFull(br, payload); err != nil {
			return stdout.String(), stderr.String(), err
		}
		if streamType == 1 {
			stdout.Write(payload)
		} else {
			stderr.Write(payload)
			if onStderrLine != nil {
				stderrPending.Write(payload)
				text := stderrPending.String()
				if idx := strings.LastIndexByte(text, '\n'); idx >= 0 {
					for _, line := range strings.Split(text[:idx], "\n") {
						onStderrLine(line)
					}
					stderrPending.Reset()
					stderrPending.WriteString(text[idx+1:])
				}
			}
		}
	}
	if onStderrLine != nil && stderrPending.Len() > 0 {
		onStderrLine(stderrPending.String())
	}
	return stdout.String(), stderr.String(), nil
}
