package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func TestParseBEPOutputs(t *testing.T) {
	root := t.TempDir()
	localApk := filepath.Join(root, "execroot", "app", "rosetta_debug.apk")
	rbeApk := filepath.Join(root, "bazel-out", "android_arm64-fastbuild", "bin", "app", "rosetta_android_test.apk")
	ignored := filepath.Join(root, "bazel-out", "android_arm64-fastbuild", "bin", "app", "validation.ok")
	for _, p := range []string{localApk, rbeApk, ignored} {
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte("ok"), 0o600); err != nil {
			t.Fatal(err)
		}
	}

	localSlash := filepath.ToSlash(localApk)
	if !strings.HasPrefix(localSlash, "/") {
		localSlash = "/" + localSlash
	}
	bepPath := filepath.Join(root, "bep.json")
	bep := fmt.Sprintf(`{"id":{"namedSet":{"id":"1"}},"namedSetOfFiles":{"files":[{"name":"app/rosetta_debug.apk","uri":"file://%s"}]}}
{"id":{"namedSet":{"id":"2"}},"namedSetOfFiles":{"files":[{"name":"app/rosetta_android_test.apk","pathPrefix":["bazel-out","android_arm64-fastbuild","bin"],"uri":"bytestream://remote.buildbuddy.io/blobs/abc/2"}],"fileSets":[{"id":"1"}]}}
{"id":{"namedSet":{"id":"3"}},"namedSetOfFiles":{"files":[{"name":"app/validation.ok","pathPrefix":["bazel-out","android_arm64-fastbuild","bin"]}]}}
{"id":{"targetCompleted":{"label":"@@//app:rosetta_debug"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"1"}]},{"name":"_validation","fileSets":[{"id":"3"}]}]}}
{"id":{"targetCompleted":{"label":"@@//app:rosetta_debug","aspect":"//bazel/ide:aspect.bzl%%ide"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"3"}]}]}}
{"id":{"targetCompleted":{"label":"//app:rosetta_android_test"}},"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"2"}]}]}}
`, localSlash)
	if err := os.WriteFile(bepPath, []byte(bep), 0o600); err != nil {
		t.Fatal(err)
	}

	byTarget, paths, err := parseBEPOutputs(root, bepPath)
	if err != nil {
		t.Fatalf("parseBEPOutputs: %v", err)
	}
	if got := byTarget["//app:rosetta_debug"]; !slices.Equal(got, []string{localApk}) {
		t.Fatalf("rosetta_debug outputs = %v, want [%s]", got, localApk)
	}
	if got := byTarget["//app:rosetta_android_test"]; !slices.Equal(got, []string{rbeApk, localApk}) {
		t.Fatalf("rosetta_android_test outputs = %v, want [%s %s]", got, rbeApk, localApk)
	}
	if !slices.Equal(paths, []string{localApk, rbeApk}) {
		t.Fatalf("flat paths = %v, want [%s %s]", paths, localApk, rbeApk)
	}
}

func TestBazelBuildArgs(t *testing.T) {
	got := bazelBuildArgs("rbe", "android_release", "/tmp/bep.json", "//app:rosetta_release")
	want := []string{
		"build",
		"--config=rbe",
		"--config=android_release",
		"--remote_download_toplevel",
		"--build_event_json_file=/tmp/bep.json",
		"//app:rosetta_release",
	}
	if !slices.Equal(got, want) {
		t.Fatalf("bazelBuildArgs = %v, want %v", got, want)
	}
}

func TestVerifyBazelVersionOutput(t *testing.T) {
	if err := verifyBazelVersionOutput("/usr/bin/bazel", "bazel 9.3.3\n", "9.3.3"); err != nil {
		t.Fatalf("unexpected error for matching version: %v", err)
	}
	if err := verifyBazelVersionOutput("/opt/homebrew/bin/bazel", "bazel 8.3.1\n", "9.3.3"); err == nil {
		t.Fatal("expected error for mismatched version, got nil")
	}
}

func TestTargetOutputsCanonicalExternalRepo(t *testing.T) {
	outputs := map[string][]string{
		"+remote_deps+box64_src//:official_tests_manifest": {"/out/manifest.json"},
		"//app:rosetta_debug":                              {"/out/app.apk"},
	}
	got, err := firstTargetOutput(outputs, "@box64_src//:official_tests_manifest")
	if err != nil || got != "/out/manifest.json" {
		t.Fatalf("firstTargetOutput external = %q, %v; want /out/manifest.json", got, err)
	}
	got, err = firstTargetOutput(outputs, "//app:rosetta_debug")
	if err != nil || got != "/out/app.apk" {
		t.Fatalf("firstTargetOutput local = %q, %v; want /out/app.apk", got, err)
	}
}

func TestResolveAdbBinPrefersSDK(t *testing.T) {
	sdk := t.TempDir()
	pt := filepath.Join(sdk, "platform-tools")
	if err := os.MkdirAll(pt, 0o755); err != nil {
		t.Fatal(err)
	}
	adbPath := filepath.Join(pt, "adb")
	if err := os.WriteFile(adbPath, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("ANDROID_HOME", sdk)
	t.Setenv("ANDROID_SDK_ROOT", "")
	if got := resolveAdbBin(""); got != adbPath {
		t.Fatalf("resolveAdbBin(ANDROID_HOME) = %q, want %q", got, adbPath)
	}

	root := t.TempDir()
	t.Setenv("ANDROID_HOME", "")
	if err := os.WriteFile(filepath.Join(root, "local.properties"), []byte("sdk.dir="+sdk+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := resolveAdbBin(root); got != adbPath {
		t.Fatalf("resolveAdbBin(local.properties) = %q, want %q", got, adbPath)
	}
}
