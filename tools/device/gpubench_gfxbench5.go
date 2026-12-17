package main

import (
	"fmt"
	"os"
	"slices"
	"strings"
	"time"
)

const (
	gfxbench5NativeDataDir = gpubenchPersistentDir + "/gfxbench5-data"
	gfxbench5GuestDataDir  = "/usr/share/gfxbench5"
)

// Official Aztec Ruins offscreen ES 3.2 and Vulkan tests from Kishonti GFXBench 5.0.
var gfxbench5DefaultScenes = []string{
	"gl_5_normal_off",
	"gl_5_high_off",
	"vulkan_5_normal_off",
	"vulkan_5_high_off",
}

func parseGfxbench5Scenes(raw string) ([]string, error) {
	var scenes []string
	for _, part := range strings.Split(raw, ",") {
		name := strings.TrimSpace(part)
		if name == "" {
			continue
		}
		if !slices.Contains(gfxbench5DefaultScenes, name) {
			return nil, fmt.Errorf("unknown GFXBench 5.0 scene %q (allowed: %s)",
				name, strings.Join(gfxbench5DefaultScenes, ","))
		}
		if !slices.Contains(scenes, name) {
			scenes = append(scenes, name)
		}
	}
	if len(scenes) == 0 {
		return nil, fmt.Errorf("-scenes5 must specify at least one GFXBench 5.0 test ID")
	}
	return scenes, nil
}

func resolveGfxbenchTextureType(suite, textureType string) (string, error) {
	if !slices.Contains([]string{"Auto", "ETC2", "ASTC"}, textureType) {
		return "", fmt.Errorf("-texture-type must be Auto, ETC2, or ASTC, got %q", textureType)
	}
	switch suite {
	case "gfxbench4":
		if textureType == "Auto" || textureType == "ETC2" {
			return "ETC2", nil
		}
		return "", fmt.Errorf("gfxbench4 data pack only includes ETC2 textures (got -texture-type %s)", textureType)
	case "gfxbench5":
		if textureType == "Auto" || textureType == "ASTC" {
			return "ASTC", nil
		}
		return "", fmt.Errorf("gfxbench5 data pack only includes ASTC textures (got -texture-type %s)", textureType)
	default:
		return "", fmt.Errorf("unsupported gfxbench suite %q", suite)
	}
}

func (r *gpubenchRunner) prepareNativeGfxbench5Data() error {
	return r.prepareNativeDataCache(
		"gfxbench5",
		r.artifacts[targetGfxbench5DataTar],
		gfxbench5NativeDataDir,
		"gfxbench5_data.tar",
	)
}

func (r *gpubenchRunner) runGfxbench5Round(side string, round int) (markRunResult, error) {
	texType, err := resolveGfxbenchTextureType("gfxbench5", r.textureType)
	if err != nil {
		return markRunResult{}, err
	}
	runRes := markRunResult{Suite: "gfxbench5", Side: side}
	bin, dataDir, writeDir := "/bin/gfxbench5", gfxbench5GuestDataDir, "/tmp"
	if side == "native" {
		bin, dataDir, writeDir = r.d.path("gfxbench5"), gfxbench5NativeDataDir, r.d.dir
	}
	playSec := 68
	if r.playTimeMs > 0 {
		playSec = (r.playTimeMs + 999) / 1000
	}
	timeout := time.Duration(max(playSec*5, 300)) * time.Second
	for _, scene := range r.scenes5 {
		fmt.Fprintf(os.Stderr, "gpubench [gfxbench5] round %d %s %s...\n", round, side, scene)
		argv := []string{
			bin, "--test", scene,
			"--config-dir", dataDir + "/config", "--data-dir", dataDir,
			"--write-dir", writeDir, "--texture-type", texType,
		}
		if r.playTimeMs > 0 {
			argv = append(argv, "--play-time", fmt.Sprintf("%d", r.playTimeMs))
		}
		stdout, stderr, err := r.execSide(side, argv, timeout, fmt.Sprintf("gfxbench5-%s-round%d-%s.log", side, round, scene))
		if err != nil {
			return runRes, fmt.Errorf("scene %s: %w", scene, err)
		}
		parsed, err := parseGfxbenchOutput(scene, stdout, stderr)
		if err != nil {
			return runRes, fmt.Errorf("scene %s: %w", scene, err)
		}
		isVulkan := parsed.API == "vulkan" || strings.HasPrefix(scene, "vulkan_")
		if isVulkan {
			if runRes.VulkanDevice == "" {
				runRes.VulkanDevice = parsed.Renderer
				runRes.VulkanVersion = parsed.GLVersion
			}
		} else if runRes.GLVersion == "" {
			runRes.Device = parsed.Renderer
			runRes.GLVersion = parsed.GLVersion
		}
		if runRes.Device == "" {
			runRes.Device = parsed.Renderer
		}
		runRes.Scenes = append(runRes.Scenes, markSceneResult{
			Scene: parsed.TestID, FPS: parsed.FPS, Frames: parsed.Frames, ElapsedMs: parsed.ElapsedMs,
		})
		fmt.Fprintf(os.Stderr, "gpubench [gfxbench5] round %d %s %s -> %.2f FPS (%.0f frames, %.1fs, %s)\n",
			round, side, scene, parsed.FPS, parsed.Frames, parsed.ElapsedMs/1000.0, parsed.Renderer)
	}
	return runRes, nil
}
