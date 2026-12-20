package main

import (
	"archive/zip"
	"bytes"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
)

func upstreamSeqJavaPath(t *testing.T) string {
	t.Helper()
	rloc := os.Getenv("SEQ_JAVA_RLOCATION")
	if rloc == "" {
		t.Fatal("SEQ_JAVA_RLOCATION is not set")
	}
	for _, root := range []string{os.Getenv("TEST_SRCDIR"), os.Getenv("RUNFILES_DIR")} {
		if root == "" {
			continue
		}
		candidate := filepath.Join(root, filepath.FromSlash(rloc))
		if _, err := os.Stat(candidate); err == nil {
			return candidate
		}
	}
	t.Fatalf("could not locate Seq.java runfile %q", rloc)
	return ""
}

func TestRewriteUpstreamSeqJava(t *testing.T) {
	raw, err := os.ReadFile(upstreamSeqJavaPath(t))
	if err != nil {
		t.Fatalf("read upstream Seq.java: %v", err)
	}
	rewritten, err := rewriteSeqJava(string(raw))
	if err != nil {
		t.Fatalf("rewriteSeqJava: %v", err)
	}
	for _, want := range []string{
		"private static volatile String loadedLibrary;",
		"private static volatile Thread loadingThread;",
		"public static synchronized void load(String libraryName)",
		"System.loadLibrary(libraryName);",
		"Universe.touch();",
		"loadedLibrary = libraryName;",
		"if (loadedLibrary == null && loadingThread != Thread.currentThread())",
	} {
		if !strings.Contains(rewritten, want) {
			t.Fatalf("rewritten Seq.java missing %q:\n%s", want, rewritten)
		}
	}
	for _, forbidden := range []string{"gojni", "setContext", "android.content.Context"} {
		if strings.Contains(rewritten, forbidden) {
			t.Fatalf("rewritten Seq.java still contains %q", forbidden)
		}
	}
}

func TestRewriteSeqJavaRejectsMissingAnchor(t *testing.T) {
	if _, err := rewriteSeqJava("package go;\npublic class Seq {}\n"); err == nil {
		t.Fatal("expected error for Seq.java missing expected anchors")
	}
}

func TestEmitRuntimeOnlySrcjarDeterministic(t *testing.T) {
	seqPath := upstreamSeqJavaPath(t)
	dir1 := t.TempDir()
	dir2 := t.TempDir()
	srcjar1 := filepath.Join(dir1, "runtime.srcjar")
	proguard1 := filepath.Join(dir1, "runtime.pro")
	srcjar2 := filepath.Join(dir2, "runtime.srcjar")
	proguard2 := filepath.Join(dir2, "runtime.pro")

	if err := emitRuntimeOnly(seqPath, srcjar1, proguard1); err != nil {
		t.Fatalf("emitRuntimeOnly(1): %v", err)
	}
	if err := emitRuntimeOnly(seqPath, srcjar2, proguard2); err != nil {
		t.Fatalf("emitRuntimeOnly(2): %v", err)
	}

	raw1, err := os.ReadFile(srcjar1)
	if err != nil {
		t.Fatalf("read srcjar1: %v", err)
	}
	raw2, err := os.ReadFile(srcjar2)
	if err != nil {
		t.Fatalf("read srcjar2: %v", err)
	}
	if !bytes.Equal(raw1, raw2) {
		t.Fatal("expected deterministic srcjar output across runs")
	}

	pg, err := os.ReadFile(proguard1)
	if err != nil {
		t.Fatalf("read proguard: %v", err)
	}
	if got, want := string(pg), "-keep class go.** { *; }\n"; got != want {
		t.Fatalf("proguard = %q, want %q", got, want)
	}

	zr, err := zip.NewReader(bytes.NewReader(raw1), int64(len(raw1)))
	if err != nil {
		t.Fatalf("zip.NewReader: %v", err)
	}
	var names []string
	contents := make(map[string]string, len(zr.File))
	wantZeroDOSMod := time.Date(1980, 0, 0, 0, 0, 0, 0, time.UTC)
	for _, f := range zr.File {
		names = append(names, f.Name)
		if f.Mode() != 0o644 {
			t.Fatalf("entry %s mode = %o, want 0644", f.Name, f.Mode())
		}
		if !f.Modified.Equal(wantZeroDOSMod) {
			t.Fatalf("entry %s Modified = %v, want %v", f.Name, f.Modified, wantZeroDOSMod)
		}
		rc, err := f.Open()
		if err != nil {
			t.Fatalf("open %s: %v", f.Name, err)
		}
		data, err := io.ReadAll(rc)
		_ = rc.Close()
		if err != nil {
			t.Fatalf("read %s: %v", f.Name, err)
		}
		contents[f.Name] = string(data)
	}

	wantNames := []string{
		"go/GoAsync.kt",
		"go/Seq.java",
		"go/Universe.java",
		"go/error.java",
	}
	if !slices.Equal(names, wantNames) {
		t.Fatalf("srcjar entries = %v, want %v", names, wantNames)
	}
	if !strings.Contains(contents["go/GoAsync.kt"], "package go\n") {
		t.Fatalf("go/GoAsync.kt missing package go")
	}
	if !strings.Contains(contents["go/Seq.java"], "public static synchronized void load(String libraryName)") {
		t.Fatalf("go/Seq.java missing load(String)")
	}
	if !strings.Contains(contents["go/Universe.java"], "Seq.touch();") {
		t.Fatalf("go/Universe.java missing Seq.touch()")
	}
	if !strings.Contains(contents["go/error.java"], "public interface error") {
		t.Fatalf("go/error.java missing error interface")
	}
}

func TestRewriteFacadeJava(t *testing.T) {
	input := "public abstract class Engine {\n\tstatic {\n\t\tSeq.touch(); // for loading the native library\n\t\t_init();\n\t}\n}\n"
	got, err := rewriteFacadeJava(input, "demo.engine")
	if err != nil {
		t.Fatalf("rewriteFacadeJava: %v", err)
	}
	if !strings.Contains(got, "\t\tSeq.load(\"demo.engine\");\n") {
		t.Fatalf("unexpected rewritten facade:\n%s", got)
	}
	if strings.Contains(got, "Seq.touch()") {
		t.Fatalf("rewritten facade still calls Seq.touch():\n%s", got)
	}

	if _, err := rewriteFacadeJava("public abstract class Empty {}", "demo.engine"); err == nil {
		t.Fatal("expected error when facade anchor is missing")
	}
	dup := input + "\n" + input
	if _, err := rewriteFacadeJava(dup, "demo.engine"); err == nil {
		t.Fatal("expected error when facade anchor appears twice")
	}
	if _, err := rewriteFacadeJava(input, ""); err == nil {
		t.Fatal("expected error when library name is empty")
	}
}
