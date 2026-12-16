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
