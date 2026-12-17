package adb

import (
	"os"
	"path/filepath"
	"testing"
)

func TestResolveBinPrefersSDK(t *testing.T) {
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
	if got := ResolveBin(""); got != adbPath {
		t.Fatalf("ResolveBin(ANDROID_HOME) = %q, want %q", got, adbPath)
	}

	root := t.TempDir()
	t.Setenv("ANDROID_HOME", "")
	if err := os.WriteFile(filepath.Join(root, "local.properties"), []byte("sdk.dir="+sdk+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := ResolveBin(root); got != adbPath {
		t.Fatalf("ResolveBin(local.properties) = %q, want %q", got, adbPath)
	}
}
