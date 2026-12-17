package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

const (
	graphicsImageRepo  = "rosetta-graphics"
	graphicsImageTag   = "latest"
	graphicsImageRef   = graphicsImageRepo + ":" + graphicsImageTag
	graphicsDefaultCtx = 48
)

type graphicsRunner struct {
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

// runGraphics executes the graphics regression gate suite on native Android and in a Rosetta display
// container, auditing SurfaceFlinger direct scanout layers and :employee EGL mtrack retention.
func runGraphics(t *tool, arguments []string) error {
	set := t.flags("[-apk APK] [-rounds 1] [-frames 60] [-kms-frames 200] [-contexts 48] [-image IMG] [-container ID] [-desktop phosh|plasma]")
	apk := set.String("apk", "", "install this APK before running (does not clear data)")
	rounds := set.Int("rounds", 1, "number of benchmark rounds; odd rounds run guest first")
	frames := set.Int("frames", 60, "frame count for batch/pipe/desktop-gl benchmarks")
	kmsFrames := set.Int("kms-frames", 200, "frame count for kms_scanout_* benchmarks")
	contexts := set.Int("contexts", graphicsDefaultCtx, "concurrent independent contexts for context_capacity")
	image := set.String("image", "", "reuse this existing container image instead of importing the minimal graphics image")
	container := set.String("container", "", "reuse this already-running display container ID for kms_scanout_*")
	desktop := set.String("desktop", "", "optional running desktop health audit: phosh or plasma")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if *rounds < 1 {
		return fmt.Errorf("-rounds must be >= 1")
	}

	r := &graphicsRunner{
		t:         t,
		image:     *image,
		container: *container,
		kmsFrames: *kmsFrames,
		frames:    *frames,
		contexts:  *contexts,
	}
	return r.execute(t.path(*apk), *apk != "", *rounds, *desktop)
}

func (r *graphicsRunner) execute(apkPath string, installAPK bool, rounds int, desktop string) error {
	if err := r.buildBinaries(); err != nil {
		return err
	}
	var err error
	if r.d, err = r.t.open(); err != nil {
		return err
	}
	defer r.d.close()

	identity, err := r.prepare(apkPath, installAPK)
	if err != nil {
		return err
	}
	identity["rounds"] = rounds
	identity["frames"] = r.frames
	identity["kms_frames"] = r.kmsFrames
	identity["contexts"] = r.contexts
	if err := writeJSON(filepath.Join(r.t.report, "identity.json"), identity); err != nil {
		return err
	}

	if r.docker, err = startDockerTunnel(r.t.cli(), r.t.serial); err != nil {
		return err
	}
	defer r.docker.close()

	if r.image == "" {
		if err := r.importMinimalImage(); err != nil {
			return err
		}
		r.image = graphicsImageRef
	}

	var allTables []string
	var lastGuestPath string
	paths := map[string]string{}
	runSide := func(round int, _, side string) error {
		lines, runErr := r.runSide(side)
		if runErr != nil {
			return fmt.Errorf("round %d %s: %w", round, side, runErr)
		}
		outPath := filepath.Join(r.t.report, fmt.Sprintf("%s-%d.jsonl", side, round))
		if err := os.WriteFile(outPath, []byte(strings.Join(lines, "\n")+"\n"), 0o644); err != nil {
			return err
		}
		paths[side] = outPath
		fmt.Fprintf(os.Stderr, "graphics round %d %s -> %s (%d records)\n", round, side, outPath, len(lines))
		return nil
	}
	onRoundEnd := func(round int) error {
		lastGuestPath = paths["guest"]
		table, sumErr := summarizeNativeVsGuest(paths["native"], paths["guest"])
		if sumErr != nil {
			return sumErr
		}
		allTables = append(allTables, fmt.Sprintf("## round %d (native vs guest)\n\n%s", round, table))
		return nil
	}
	if err := runBenchmarkRounds(rounds, nil, []string{"native", "guest"}, runSide, onRoundEnd); err != nil {
		return err
	}
	if desktop != "" {
		audit := r.auditDesktop(desktop)
		if err := writeJSON(filepath.Join(r.t.report, "desktop-audit.json"), audit); err != nil {
			return err
		}
		allTables = append(allTables, fmt.Sprintf("## desktop audit (%s)\n\n%s", desktop, audit.summary()))
	}
	summary := strings.Join(allTables, "\n\n")
	fmt.Println(summary)
	fmt.Fprintf(os.Stderr, "graphics guest jsonl: %s\n", lastGuestPath)
	return os.WriteFile(filepath.Join(r.t.report, "summary.txt"), []byte(summary+"\n"), 0o644)
}

func (r *graphicsRunner) runSide(side string) ([]string, error) {
	if side == "native" {
		return r.runNativeCore()
	}
	return r.runGuestSuite()
}

func (r *graphicsRunner) buildBinaries() error {
	outputs, _, err := r.t.bazelBuildOutputs(
		"",
		"//tests/graphics:gfxbench",
		"//tests/graphics:gfxbench_android",
	)
	if err != nil {
		return err
	}
	if r.guestELF, err = firstTargetOutput(outputs, "//tests/graphics:gfxbench"); err != nil {
		return err
	}
	if r.androidELF, err = firstTargetOutput(outputs, "//tests/graphics:gfxbench_android"); err != nil {
		return err
	}
	return nil
}

func (r *graphicsRunner) prepare(apk string, install bool) (map[string]any, error) {
	if install {
		if err := r.d.InstallAPK(apk, false); err != nil {
			return nil, err
		}
	}
	r.d.EnsureScreenAwake()
	if err := r.d.startMainActivity(); err != nil {
		return nil, err
	}
	if err := r.d.push(r.androidELF, "gfxbench_android"); err != nil {
		return nil, err
	}
	meta, err := r.t.collectDeviceMeta(r.d, appPackage, true)
	if err != nil {
		return nil, err
	}
	identity := meta.gfxIdentity()
	identity["guest_sha256"], _ = fileDigest(r.guestELF)
	identity["android_sha256"], _ = fileDigest(r.androidELF)
	return identity, nil
}

func (r *graphicsRunner) runNativeCore() ([]string, error) {
	argv := r.t.taskset([]string{
		r.d.path("gfxbench_android"),
		"--suite", "core",
		"--contexts", strconv.Itoa(r.contexts),
		"--frames", strconv.Itoa(r.frames),
	})
	var stdout, stderr bytes.Buffer
	_, err := r.d.Run(argv, &stdout, &stderr)
	if err != nil {
		return nil, err
	}
	lines := extractGfxJSONL(stdout.String())
	if len(lines) == 0 {
		return nil, fmt.Errorf("native gfxbench produced no JSONL records; stderr=%s", stderr.String())
	}
	return lines, nil
}

func (r *graphicsRunner) importMinimalImage() error {
	tarBytes, err := buildTarBytes(0, 0, func(b *tarBuilder) error {
		if err := b.addGlibcAndBusybox(nil, []string{"sh", "sleep", "touch", "rm", "cat", "ls"}); err != nil {
			return err
		}
		return b.copyFile("bin/gfxbench", r.guestELF)
	})
	if err != nil {
		return err
	}
	return r.docker.importImage(graphicsImageRepo, graphicsImageTag, tarBytes)
}

func (r *graphicsRunner) runGuestSuite() ([]string, error) {
	// 1. Run headless core + desktop_gl_mobileglues + persistent_buffer_storage cases in dedicated display containers.
	var lines []string
	for _, job := range []struct {
		tag, desc string
		cmd       []string
	}{
		{"core", "core suite", []string{"/bin/gfxbench", "--suite", "core", "--contexts", strconv.Itoa(r.contexts), "--frames", strconv.Itoa(r.frames)}},
		{"desktop-gl", "desktop_gl_mobileglues", []string{"/bin/gfxbench", "--suite", "case:desktop_gl_mobileglues", "--frames", strconv.Itoa(r.frames)}},
		{"persistent-buf", "persistent_buffer_storage", []string{"/bin/gfxbench", "--suite", "case:persistent_buffer_storage", "--frames", strconv.Itoa(r.frames)}},
	} {
		out, errOut, err := r.runOneShotContainer(job.tag, job.cmd)
		parsed := extractGfxJSONL(out)
		if err != nil && len(parsed) == 0 {
			return nil, fmt.Errorf("guest %s failed: %w\nstderr: %s", job.desc, err, errOut)
		}
		if strings.TrimSpace(errOut) != "" {
			fmt.Fprintf(os.Stderr, "%s\n", strings.TrimSpace(errOut))
		}
		lines = append(lines, parsed...)
	}

	// 2. Run KMS scanout cases + 8x EGL mtrack leak audit inside an attached foreground display container.
	kmsLines, err := r.runAttachedKmsAndLeakAudit()
	if err != nil {
		return nil, err
	}
	return append(lines, kmsLines...), nil
}

func (r *graphicsRunner) runOneShotContainer(tag string, cmd []string) (string, string, error) {
	stdout, stderr, code, err := r.docker.runContainer(r.image, cmd, map[string]string{
		"dev.asl.display": "true",
	}, nil, 3*time.Minute)
	if err != nil {
		return stdout, stderr, fmt.Errorf("run %s container: %w", tag, err)
	}
	if code != 0 {
		return stdout, stderr, fmt.Errorf("container %s exited with status %d", tag, code)
	}
	return stdout, stderr, nil
}

func (r *graphicsRunner) runAttachedKmsAndLeakAudit() ([]string, error) {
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

	r.d.EnsureScreenAwake()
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

func (r *graphicsRunner) copyGfxbenchIntoContainer(cid, dstDir string) error {
	tarBytes, err := buildTarBytes(0, 0, func(b *tarBuilder) error {
		return b.copyFile("gfxbench", r.guestELF)
	})
	if err != nil {
		return err
	}
	return r.docker.putArchive(cid, dstDir, tarBytes)
}

func (r *graphicsRunner) runDisplayCmd(timeout time.Duration, args ...string) error {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	argv := adb.APEArgv(r.t.cli(), append([]string{"--device", r.t.serial, "display"}, args...)...)
	out, err := exec.CommandContext(ctx, argv[0], argv[1:]...).CombinedOutput()
	if err != nil {
		return fmt.Errorf("devtools display %s: %w (%s)", strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return nil
}

func (r *graphicsRunner) attachDisplayActivity(containerID string) error {
	return r.runDisplayCmd(30*time.Second, "open", containerID, "--name", "graphics")
}

func (r *graphicsRunner) closeDisplayActivity() {
	_ = r.runDisplayCmd(15*time.Second, "close")
}

func (r *graphicsRunner) waitForDisplaySurfaceAttached(timeout time.Duration) error {
	deadline := time.Now().Add(timeout)
	marker := "SurfaceView[" + appPackage + "/"
	for time.Now().Before(deadline) {
		out, err := r.d.Shell("dumpsys", "SurfaceFlinger")
		if err == nil && strings.Contains(out, marker) {
			// Allow surfaceCreated -> DisplayTrade.attachSurface() IPC to finish.
			time.Sleep(600 * time.Millisecond)
			return nil
		}
		time.Sleep(250 * time.Millisecond)
	}
	return fmt.Errorf("timed out after %s waiting for %s to attach in SurfaceFlinger", timeout, marker)
}

func (r *graphicsRunner) execKmsCaseWithSFAudit(cid, gfxBin, caseName string) (string, error) {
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
					layerMax = max(layerMax, layers)
					fallbackMax = max(fallbackMax, fallbacks)
					sfMu.Unlock()
					time.Sleep(150 * time.Millisecond)
				}
			}()
		})
	}

	stdout, stderr, execErr := r.docker.execContainerStream(
		cid,
		[]string{gfxBin, "--suite", "case:" + caseName, "--kms-frames", strconv.Itoa(r.kmsFrames)},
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

func (r *graphicsRunner) sampleSurfaceFlingerLayers() (layers, fallbacks int) {
	out, err := r.d.Shell("dumpsys", "SurfaceFlinger")
	if err != nil {
		return 0, 0
	}
	return parseSurfaceFlingerLayers(out)
}

func (r *graphicsRunner) sampleEmployeeEglMtrackKiB() (int64, error) {
	psOut, err := r.d.Shell("ps", "-A", "-o", "PID,NAME")
	if err != nil {
		return 0, fmt.Errorf("ps employee processes: %w", err)
	}
	var total int64
	employees, matched := 0, 0
	for _, line := range strings.Split(psOut, "\n") {
		fields := strings.Fields(line)
		if len(fields) < 2 || !strings.HasPrefix(fields[1], appPackage+":employee") {
			continue
		}
		employees++
		memOut, err := r.d.Shell("dumpsys", "meminfo", fields[0])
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

func (r *graphicsRunner) auditDesktop(kind string) desktopAuditReport {
	layers, fallbacks := r.sampleSurfaceFlingerLayers()
	logOut, _ := r.d.Shell("logcat", "-d", "-t", "500")
	topOut, _ := r.d.Shell("top", "-b", "-n", "1")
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
