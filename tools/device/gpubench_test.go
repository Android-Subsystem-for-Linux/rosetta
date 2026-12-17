package main

import (
	"strings"
	"testing"
)

func TestParseGfxbench4AndSummary(t *testing.T) {
	natManh, err := parseGfxbenchOutput("gl_manhattan_off",
		`{"elapsed_ms":60120,"fps":82.4,"frames":4954,"gl_version":"OpenGL ES 3.2","renderer":"Adreno 619","score":4954,"status":"OK","test_id":"gl_manhattan_off","unit":"frames"}`, "")
	if err != nil {
		t.Fatalf("parse native: %v", err)
	}
	gstManh, err := parseGfxbenchOutput("gl_manhattan_off",
		`{"elapsed_ms":60080,"fps":74.16,"frames":4456,"gl_version":"OpenGL ES 3.1","renderer":"Adreno 619","score":4456,"status":"OK","test_id":"gl_manhattan_off","unit":"frames"}`, "")
	if err != nil {
		t.Fatalf("parse guest: %v", err)
	}
	nat := markRunResult{Suite: "gfxbench4", Side: "native", Device: natManh.Renderer, Scenes: []markSceneResult{
		{Scene: natManh.TestID, FPS: natManh.FPS}, {Scene: "gl_alu2_off", FPS: 120.0},
	}}
	gst := markRunResult{Suite: "gfxbench4", Side: "guest", Device: gstManh.Renderer, Scenes: []markSceneResult{
		{Scene: gstManh.TestID, FPS: gstManh.FPS}, {Scene: "gl_alu2_off", FPS: 114.0},
	}}
	md := summarizeGPUBench("gfxbench4", []markRunResult{nat}, []markRunResult{gst})
	for _, want := range []string{
		"| `gl_manhattan_off` | 82.40 | 74.16 | 90.0% |",
		"| `gl_alu2_off` | 120.00 | 114.00 | 95.0% |",
		"| **Geometric Mean** | - | - | **92.5%** |",
	} {
		if !strings.Contains(md, want) {
			t.Fatalf("summary missing %q:\n%s", want, md)
		}
	}
	for _, bad := range []string{"", "{broken}", `{"test_id":"gl_alu2_off","status":"OK","fps":10}`, `{"test_id":"gl_manhattan_off","status":"FAILED","fps":0}`} {
		if _, err := parseGfxbenchOutput("gl_manhattan_off", bad, ""); err == nil {
			t.Fatalf("expected error for %q", bad)
		}
	}
}

func TestParseGfxbench5AndSummary(t *testing.T) {
	natGL, err := parseGfxbenchOutput("gl_5_normal_off",
		`{"api":"gles","elapsed_ms":64300,"fps":20.0,"frames":1286,"gl_version":"OpenGL ES 3.2","renderer":"Adreno 619","score":1286,"status":"OK","test_id":"gl_5_normal_off","unit":"frames"}`, "")
	if err != nil || natGL.API != "gles" {
		t.Fatalf("parse native gles: %v %+v", err, natGL)
	}
	gstVK, err := parseGfxbenchOutput("vulkan_5_normal_off",
		`{"api":"vulkan","elapsed_ms":64300,"fps":22.0,"frames":1414,"gl_version":"0x403000 0x1","renderer":"0x6010901 - Virtio-GPU GFXStream","score":1414,"status":"OK","test_id":"vulkan_5_normal_off","unit":"frames"}`, "")
	if err != nil || gstVK.API != "vulkan" {
		t.Fatalf("parse guest vulkan: %v %+v", err, gstVK)
	}
	nat := markRunResult{
		Suite: "gfxbench5", Side: "native",
		Device: natGL.Renderer, GLVersion: natGL.GLVersion,
		VulkanDevice: "0x6010901 - Adreno (TM) 619", VulkanVersion: "0x403000 0x1",
		Scenes: []markSceneResult{
			{Scene: "gl_5_normal_off", FPS: 20.0},
			{Scene: "vulkan_5_normal_off", FPS: 25.0},
		},
	}
	gst := markRunResult{
		Suite: "gfxbench5", Side: "guest",
		Device: "Adreno 619 (gfxstream)", GLVersion: "OpenGL ES 3.2",
		VulkanDevice: gstVK.Renderer, VulkanVersion: gstVK.GLVersion,
		Scenes: []markSceneResult{
			{Scene: "gl_5_normal_off", FPS: 18.0},
			{Scene: "vulkan_5_normal_off", FPS: 22.0},
		},
	}
	md := summarizeGPUBench("gfxbench5", []markRunResult{nat}, []markRunResult{gst})
	for _, want := range []string{
		"- Native GLES: `Adreno 619` (`OpenGL ES 3.2`)",
		"- Guest Vulkan: `0x6010901 - Virtio-GPU GFXStream` (`0x403000 0x1`)",
		"| `gl_5_normal_off` | 20.00 | 18.00 | 90.0% |",
		"| `vulkan_5_normal_off` | 25.00 | 22.00 | 88.0% |",
		"| **Geometric Mean** | - | - | **89.0%** |",
		"| Normal (1080p) | 25.00 / 20.00 (**125.0%**) | 22.00 / 18.00 (**122.2%**) |",
	} {
		if !strings.Contains(md, want) {
			t.Fatalf("summary missing %q:\n%s", want, md)
		}
	}
}

func TestGfxbenchOptionsValidation(t *testing.T) {
	scenes, err := parseGfxbench4Scenes("gl_manhattan_off, gl_alu2_off, gl_manhattan_off")
	if err != nil || len(scenes) != 2 {
		t.Fatalf("valid gfxbench4 scenes failed: %v %v", scenes, err)
	}
	if _, err := parseGfxbench4Scenes("gl_4_off"); err == nil {
		t.Fatal("expected error for unsupported gfxbench4 scene")
	}
	scenes5, err := parseGfxbench5Scenes("gl_5_normal_off, vulkan_5_high_off, gl_5_normal_off")
	if err != nil || len(scenes5) != 2 {
		t.Fatalf("valid gfxbench5 scenes failed: %v %v", scenes5, err)
	}
	if _, err := parseGfxbench5Scenes("gl_manhattan_off"); err == nil {
		t.Fatal("expected error for unsupported gfxbench5 scene")
	}
	if tex, err := resolveGfxbenchTextureType("gfxbench4", "Auto"); err != nil || tex != "ETC2" {
		t.Fatalf("gfxbench4 Auto should resolve to ETC2, got %q %v", tex, err)
	}
	if tex, err := resolveGfxbenchTextureType("gfxbench5", "Auto"); err != nil || tex != "ASTC" {
		t.Fatalf("gfxbench5 Auto should resolve to ASTC, got %q %v", tex, err)
	}
	for _, tc := range []struct {
		suite, tex string
		playMs     int
		wantErr    bool
	}{
		{"all", "Auto", 0, false},
		{"gfxbench4", "ETC2", 10000, false},
		{"gfxbench5", "ASTC", 10000, false},
		{"vkmark", "ASTC", 0, false},
		{"all", "ETC2", 0, true},
		{"all", "ASTC", 0, true},
		{"gfxbench4", "ASTC", 0, true},
		{"gfxbench5", "ETC2", 0, true},
		{"gfxbench5", "DXT1", 0, true},
		{"gfxbench4", "Auto", 500, true},
	} {
		err := validateGfxbenchOptions(tc.suite, tc.playMs, tc.tex)
		if (err != nil) != tc.wantErr {
			t.Fatalf("validateGfxbenchOptions(%q, %d, %q) err=%v wantErr=%v", tc.suite, tc.playMs, tc.tex, err, tc.wantErr)
		}
	}
}

func TestParseVkmarkOutputAndSummary(t *testing.T) {
	nativeOut := "    Device Name:    Adreno (TM) 619\n" +
		"[vertex] device-local=true: FPS: 5415 FrameTime: 0.185 ms\n" +
		"[shading] shading=phong: FPS: 2833 FrameTime: 0.353 ms\n" +
		"[cube] <default>: FPS: 7379 FrameTime: 0.136 ms\n" +
		"                                   vkmark Score: 5209\n"
	guestOut := "    Device Name:    Virtio-GPU GFXStream (Adreno (TM) 619)\n" +
		"[vertex] device-local=true: FPS: 3421 FrameTime: 0.292 ms\n" +
		"[shading] shading=phong: FPS: 2682 FrameTime: 0.373 ms\n" +
		"[cube] <default>: FPS: 3017 FrameTime: 0.331 ms\n" +
		"                                   vkmark Score: 3040\n"
	nat, err := parseVkmarkOutput("native", nativeOut, "")
	if err != nil {
		t.Fatalf("parse native: %v", err)
	}
	gst, err := parseVkmarkOutput("guest", guestOut, "")
	if err != nil {
		t.Fatalf("parse guest: %v", err)
	}
	md := summarizeGPUBench("vkmark", []markRunResult{nat}, []markRunResult{gst})
	if !strings.Contains(md, "**vkmark Score** | **5209** | **3040** | **58.4%**") || !strings.Contains(md, "94.7%") {
		t.Fatalf("unexpected summary:\n%s", md)
	}
	if _, err := parseVkmarkOutput("guest", "empty output", ""); err == nil {
		t.Fatal("expected error for incomplete output")
	}
}
