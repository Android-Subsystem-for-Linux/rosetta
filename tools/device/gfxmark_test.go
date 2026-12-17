package main

import (
	"strings"
	"testing"
)

func TestParseGfxbench4AndSummary(t *testing.T) {
	natManh, err := parseGfxbench4Output("gl_manhattan_off",
		`{"elapsed_ms":60120,"fps":82.4,"frames":4954,"gl_version":"OpenGL ES 3.2","renderer":"Adreno 619","score":4954,"status":"OK","test_id":"gl_manhattan_off","unit":"frames"}`, "")
	if err != nil {
		t.Fatalf("parse native: %v", err)
	}
	gstManh, err := parseGfxbench4Output("gl_manhattan_off",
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
	md := summarizeGfxMark("gfxbench4", []markRunResult{nat}, []markRunResult{gst})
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
		if _, err := parseGfxbench4Output("gl_manhattan_off", bad, ""); err == nil {
			t.Fatalf("expected error for %q", bad)
		}
	}
}

func TestGfxbench4OptionsValidation(t *testing.T) {
	scenes, err := parseGfxbench4Scenes("gl_manhattan_off, gl_alu2_off, gl_manhattan_off")
	if err != nil || len(scenes) != 2 {
		t.Fatalf("valid scenes failed: %v %v", scenes, err)
	}
	if _, err := parseGfxbench4Scenes("gl_4_off"); err == nil {
		t.Fatal("expected error for unsupported scene")
	}
	if err := validateGfxbench4Options(0, "Auto"); err != nil {
		t.Fatalf("default options should be valid: %v", err)
	}
	if err := validateGfxbench4Options(500, "Auto"); err == nil {
		t.Fatal("expected error for play-time < 1000")
	}
	if err := validateGfxbench4Options(0, "DXT1"); err == nil {
		t.Fatal("expected error for unsupported texture-type")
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
	md := summarizeGfxMark("vkmark", []markRunResult{nat}, []markRunResult{gst})
	if !strings.Contains(md, "**vkmark Score** | **5209** | **3040** | **58.4%**") || !strings.Contains(md, "94.7%") {
		t.Fatalf("unexpected summary:\n%s", md)
	}
	if _, err := parseVkmarkOutput("guest", "empty output", ""); err == nil {
		t.Fatal("expected error for incomplete output")
	}
}
