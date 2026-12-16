package main

import (
	"strings"
	"testing"
)

func TestParseGlmark2Output(t *testing.T) {
	stdout := `=======================================================
    glmark2 2023.01
=======================================================
    OpenGL Information
    GL_VENDOR:      Qualcomm
    GL_RENDERER:    Adreno (TM) 619
    GL_VERSION:     OpenGL ES 3.2
=======================================================
[build] use-vbo=true: FPS: 4783 FrameTime: 0.209 ms
[desktop] blur-radius=5:effect=blur:passes=1:separable=true:windows=4: FPS: 957 FrameTime: 1.045 ms
[buffer] columns=200:interleave=false:update-dispersion=0.9:update-fraction=0.5:update-method=map: Unsupported
[terrain] <default>: FPS: 133 FrameTime: 7.549 ms
=======================================================
                                  glmark2 Score: 2815
=======================================================
`
	stderr := "Warning: Sync objects not supported, falling back to glFinish\n"
	res, err := parseMarkOutput("glmark2", "guest", stdout, stderr)
	if err != nil {
		t.Fatalf("parseMarkOutput: %v", err)
	}
	if res.Device != "Adreno (TM) 619" {
		t.Fatalf("device = %q, want Adreno (TM) 619", res.Device)
	}
	if res.Score != 2815 {
		t.Fatalf("score = %d, want 2815", res.Score)
	}
	if len(res.Scenes) != 3 || res.Scenes[0].FPS != 4783 || res.Scenes[2].FPS != 133 {
		t.Fatalf("unexpected scenes: %+v", res.Scenes)
	}
	if len(res.Warnings) != 1 || !strings.Contains(res.Warnings[0], "Sync objects") {
		t.Fatalf("unexpected warnings: %+v", res.Warnings)
	}
}

func TestParseVkmarkOutputAndSummary(t *testing.T) {
	nativeOut := `=======================================================
    vkmark 2025.01
=======================================================
    Device Name:    Adreno (TM) 619
=======================================================
[vertex] device-local=true: FPS: 5415 FrameTime: 0.185 ms
[shading] shading=phong: FPS: 2833 FrameTime: 0.353 ms
[cube] <default>: FPS: 7379 FrameTime: 0.136 ms
=======================================================
                                   vkmark Score: 5209
=======================================================
`
	guestOut := `=======================================================
    vkmark 2025.01
=======================================================
    Device Name:    Virtio-GPU GFXStream (Adreno (TM) 619)
=======================================================
[vertex] device-local=true: FPS: 3421 FrameTime: 0.292 ms
[shading] shading=phong: FPS: 2682 FrameTime: 0.373 ms
[cube] <default>: FPS: 3017 FrameTime: 0.331 ms
=======================================================
                                   vkmark Score: 3040
=======================================================
`
	nat, err := parseMarkOutput("vkmark", "native", nativeOut, "")
	if err != nil {
		t.Fatalf("parse native: %v", err)
	}
	gst, err := parseMarkOutput("vkmark", "guest", guestOut, "")
	if err != nil {
		t.Fatalf("parse guest: %v", err)
	}
	md := summarizeGfxMark("vkmark", []markRunResult{nat}, []markRunResult{gst})
	if !strings.Contains(md, "**vkmark Score** | **5209** | **3040** | **58.4%**") {
		t.Fatalf("unexpected summary table:\n%s", md)
	}
	if !strings.Contains(md, "94.7%") {
		t.Fatalf("expected shading 94.7%% in summary:\n%s", md)
	}
}

func TestParseMarkOutputIncompleteFails(t *testing.T) {
	if _, err := parseMarkOutput("vkmark", "guest", "empty output", ""); err == nil {
		t.Fatal("expected error for incomplete benchmark output")
	}
}
