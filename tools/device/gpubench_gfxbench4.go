package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

const (
	gpubenchPersistentDir  = "/data/local/tmp/rosetta-gpubench"
	gfxbench4NativeDataDir = gpubenchPersistentDir + "/gfxbench4-data"
	gfxbench4GuestDataDir  = "/usr/share/gfxbench4"
	gpubenchDigestLabel    = "dev.asl.gpubench.digest"
)

// Official 1920x1080 offscreen GLES 3.0 / 3.1 tests from Kishonti GFXBench 4.0.
var gfxbench4DefaultScenes = []string{
	"gl_manhattan_off",
	"gl_manhattan31_off",
	"gl_driver2_off",
	"gl_alu2_off",
	"gl_fill2_off",
}

type gfxbenchSceneJSON struct {
	TestID    string  `json:"test_id"`
	API       string  `json:"api,omitempty"`
	FPS       float64 `json:"fps"`
	Frames    float64 `json:"frames"`
	Score     float64 `json:"score"`
	Unit      string  `json:"unit"`
	ElapsedMs float64 `json:"elapsed_ms"`
	Renderer  string  `json:"renderer"`
	GLVersion string  `json:"gl_version"`
	Status    string  `json:"status"`
	Error     string  `json:"error,omitempty"`
}

func parseGfxbench4Scenes(raw string) ([]string, error) {
	var scenes []string
	for _, part := range strings.Split(raw, ",") {
		name := strings.TrimSpace(part)
		if name == "" {
			continue
		}
		if !slices.Contains(gfxbench4DefaultScenes, name) {
			return nil, fmt.Errorf("unknown GFXBench 4.0 scene %q (allowed: %s)",
				name, strings.Join(gfxbench4DefaultScenes, ","))
		}
		if !slices.Contains(scenes, name) {
			scenes = append(scenes, name)
		}
	}
	if len(scenes) == 0 {
		return nil, fmt.Errorf("-scenes must specify at least one GFXBench 4.0 test ID")
	}
	return scenes, nil
}

func validateGfxbenchOptions(suite string, playTimeMs int, textureType string) error {
	if playTimeMs < 0 || (playTimeMs > 0 && playTimeMs < 1000) {
		return fmt.Errorf("-play-time must be 0 (official config) or >= 1000 ms, got %d", playTimeMs)
	}
	if !slices.Contains([]string{"Auto", "ETC2", "ASTC"}, textureType) {
		return fmt.Errorf("-texture-type must be Auto, ETC2, or ASTC, got %q", textureType)
	}
	for _, s := range []string{"gfxbench4", "gfxbench5"} {
		if suite == "all" || suite == s {
			if _, err := resolveGfxbenchTextureType(s, textureType); err != nil {
				return err
			}
		}
	}
	return nil
}

func fileStamp(p string) (string, error) {
	fi, err := os.Stat(p)
	if err != nil {
		return "", err
	}
	digest, err := fileDigest(p)
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("%s %d", digest, fi.Size()), nil
}

// prepareNativeDataCache extracts a benchmark asset tar under a persistent device directory
// and skips re-pushing when the SHA-256 + size stamp matches.
func (r *gpubenchRunner) prepareNativeDataCache(label, tarPath, destDir, remoteTarName string) error {
	stamp, err := fileStamp(tarPath)
	if err != nil {
		return fmt.Errorf("fingerprint %s data tar: %w", label, err)
	}
	stampFile := destDir + "/.stamp"
	if existing, err := r.d.shell("cat", stampFile); err == nil && strings.TrimSpace(existing) == stamp {
		if _, err := r.d.shell("test", "-d", destDir+"/config"); err == nil {
			fmt.Fprintf(os.Stderr, "gpubench: reusing cached native %s data (%s)\n", label, stamp[:16])
			return nil
		}
	}
	fmt.Fprintf(os.Stderr, "gpubench: pushing and extracting %s data to %s...\n", label, destDir)
	remoteTar := gpubenchPersistentDir + "/" + remoteTarName
	if _, err := r.d.shell("sh", "-c", fmt.Sprintf("rm -rf %s && mkdir -p %s",
		quote([]string{destDir}), quote([]string{destDir}))); err != nil {
		return err
	}
	if _, err := r.d.output("push", tarPath, remoteTar); err != nil {
		return err
	}
	if _, err := r.d.shell("tar", "-xf", remoteTar, "-C", destDir); err != nil {
		_, _ = r.d.shell("rm", "-f", remoteTar)
		return fmt.Errorf("extract %s data on device: %w", label, err)
	}
	_, _ = r.d.shell("rm", "-f", remoteTar)
	_, err = r.d.shell("sh", "-c", fmt.Sprintf("printf '%%s\\n' %s > %s", quote([]string{stamp}), quote([]string{stampFile})))
	return err
}

func (r *gpubenchRunner) prepareNativeGfxbench4Data() error {
	return r.prepareNativeDataCache(
		"gfxbench4",
		r.artifacts[targetGfxbench4DataTar],
		gfxbench4NativeDataDir,
		"gfxbench4_data.tar",
	)
}

func (r *gpubenchRunner) imageContentDigest(libcPath, busyboxPath string) (string, error) {
	h := sha256.New()
	_, _ = fmt.Fprintf(h, "suite=%s\n", r.suite)
	inputs := []string{libcPath, busyboxPath}
	if r.hasSuite("gfxbench4") {
		inputs = append(inputs, r.artifacts[targetGfxbench4Linux], r.artifacts[targetGfxbench4DataTar])
	}
	if r.hasSuite("gfxbench5") {
		inputs = append(inputs, r.artifacts[targetGfxbench5Linux], r.artifacts[targetGfxbench5DataTar])
	}
	if r.hasSuite("vkmark") {
		inputs = append(inputs, r.artifacts[targetVkmarkLinux], r.artifacts[targetOffscreenLinux], r.artifacts[targetVkmarkDataTar])
	}
	for _, p := range inputs {
		stamp, err := fileStamp(p)
		if err != nil {
			return "", fmt.Errorf("hash image input %s: %w", p, err)
		}
		_, _ = fmt.Fprintf(h, "%s:%s\n", filepath.Base(p), stamp)
	}
	return hex.EncodeToString(h.Sum(nil))[:16], nil
}

func (dt *dockerTunnel) imageLabel(ref, key string) (string, bool, error) {
	data, code, err := dt.doJSON(http.MethodGet, "/images/"+url.PathEscape(ref)+"/json", nil, 15*time.Second)
	if err != nil || code == http.StatusNotFound {
		return "", false, err
	}
	if code != http.StatusOK {
		return "", false, fmt.Errorf("inspect image %s status=%d body=%s", ref, code, string(data))
	}
	var inspected struct {
		Config struct {
			Labels map[string]string `json:"Labels"`
		} `json:"Config"`
	}
	if err := json.Unmarshal(data, &inspected); err != nil {
		return "", false, err
	}
	val, ok := inspected.Config.Labels[key]
	return val, ok, nil
}

func (dt *dockerTunnel) importImageFile(repo, tag, tarPath string, labels map[string]string, timeout time.Duration) error {
	f, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open image tar %s: %w", tarPath, err)
	}
	defer func() { _ = f.Close() }()
	fi, err := f.Stat()
	if err != nil {
		return err
	}
	q := url.Values{"fromSrc": {"-"}, "repo": {repo}, "tag": {tag}}
	for k, v := range labels {
		q.Add("changes", fmt.Sprintf("LABEL %s=%s", k, v))
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://docker/images/create?"+q.Encode(), f)
	if err != nil {
		return err
	}
	req.ContentLength = fi.Size()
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

func (r *gpubenchRunner) runGfxbench4Round(side string, round int) (markRunResult, error) {
	texType, err := resolveGfxbenchTextureType("gfxbench4", r.textureType)
	if err != nil {
		return markRunResult{}, err
	}
	runRes := markRunResult{Suite: "gfxbench4", Side: side}
	bin, dataDir, writeDir := "/bin/gfxbench4", gfxbench4GuestDataDir, "/tmp"
	if side == "native" {
		bin, dataDir, writeDir = r.d.path("gfxbench4"), gfxbench4NativeDataDir, r.d.dir
	}
	playSec := 65
	if r.playTimeMs > 0 {
		playSec = (r.playTimeMs + 999) / 1000
	}
	timeout := time.Duration(max(playSec*4, 180)) * time.Second
	for _, scene := range r.scenes {
		fmt.Fprintf(os.Stderr, "gpubench [gfxbench4] round %d %s %s...\n", round, side, scene)
		argv := []string{
			bin, "--test", scene,
			"--config-dir", dataDir + "/config", "--data-dir", dataDir,
			"--write-dir", writeDir, "--texture-type", texType,
		}
		if r.playTimeMs > 0 {
			argv = append(argv, "--play-time", fmt.Sprintf("%d", r.playTimeMs))
		}
		stdout, stderr, err := r.execSide(side, argv, timeout, fmt.Sprintf("gfxbench4-%s-round%d-%s.log", side, round, scene))
		if err != nil {
			return runRes, fmt.Errorf("scene %s: %w", scene, err)
		}
		parsed, err := parseGfxbenchOutput(scene, stdout, stderr)
		if err != nil {
			return runRes, fmt.Errorf("scene %s: %w", scene, err)
		}
		if runRes.Device == "" {
			runRes.Device = parsed.Renderer
			runRes.GLVersion = parsed.GLVersion
		}
		runRes.Scenes = append(runRes.Scenes, markSceneResult{
			Scene: parsed.TestID, FPS: parsed.FPS, Frames: parsed.Frames, ElapsedMs: parsed.ElapsedMs,
		})
		fmt.Fprintf(os.Stderr, "gpubench [gfxbench4] round %d %s %s -> %.2f FPS (%.0f frames, %.1fs, %s)\n",
			round, side, scene, parsed.FPS, parsed.Frames, parsed.ElapsedMs/1000.0, parsed.Renderer)
	}
	return runRes, nil
}

func parseGfxbenchOutput(expectedScene, stdout, stderr string) (gfxbenchSceneJSON, error) {
	var jsonLine string
	for _, raw := range strings.Split(stdout, "\n") {
		if t := strings.TrimSpace(raw); strings.HasPrefix(t, "{") && strings.HasSuffix(t, "}") {
			jsonLine = t
		}
	}
	if jsonLine == "" {
		return gfxbenchSceneJSON{}, fmt.Errorf("no JSON result for %s (stderr: %s)", expectedScene, strings.TrimSpace(stderr))
	}
	var res gfxbenchSceneJSON
	if err := json.Unmarshal([]byte(jsonLine), &res); err != nil {
		return gfxbenchSceneJSON{}, fmt.Errorf("invalid JSON for %s: %w", expectedScene, err)
	}
	if expectedScene != "" && res.TestID != expectedScene {
		return res, fmt.Errorf("mismatched test_id %q, want %q", res.TestID, expectedScene)
	}
	if res.Status != "OK" || res.FPS <= 0 {
		return res, fmt.Errorf("test %s failed (status=%q fps=%.4f err=%q)", res.TestID, res.Status, res.FPS, res.Error)
	}
	return res, nil
}
