package webui

import (
	"archive/zip"
	"bytes"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	goerofs "github.com/erofs/go-erofs"
	"github.com/labstack/echo/v5"
)

func buildTestFontsEROFS(t *testing.T, files map[string][]byte) []byte {
	t.Helper()
	tmp := t.TempDir()
	outPath := filepath.Join(tmp, "fonts.erofs")
	outFile, err := os.Create(outPath)
	if err != nil {
		t.Fatal(err)
	}
	w := goerofs.Create(
		outFile,
		goerofs.WithBlockSize(16384),
		goerofs.WithBuildTime(0, 0),
		goerofs.WithTempDir(tmp),
	)
	if err := w.Mkdir("/", 0o555); err != nil {
		_ = w.Close()
		_ = outFile.Close()
		t.Fatal(err)
	}
	for _, dir := range []string{"/harmonyos-sans", "/jetbrains-mono"} {
		if err := w.Mkdir(dir, 0o555); err != nil {
			_ = w.Close()
			_ = outFile.Close()
			t.Fatal(err)
		}
	}
	for rel, content := range files {
		dst, err := w.Create("/" + rel)
		if err != nil {
			_ = w.Close()
			_ = outFile.Close()
			t.Fatal(err)
		}
		if _, err := dst.Write(content); err != nil {
			_ = dst.Close()
			_ = w.Close()
			_ = outFile.Close()
			t.Fatal(err)
		}
		if err := dst.Close(); err != nil {
			_ = w.Close()
			_ = outFile.Close()
			t.Fatal(err)
		}
		if err := w.Chmod("/"+rel, 0o444); err != nil {
			_ = w.Close()
			_ = outFile.Close()
			t.Fatal(err)
		}
	}
	if err := w.Close(); err != nil {
		_ = outFile.Close()
		t.Fatal(err)
	}
	if err := outFile.Close(); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(outPath)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func buildTestBaseAPK(t *testing.T, indexHTML string) string {
	t.Helper()
	apkPath := filepath.Join(t.TempDir(), "base.apk")
	f, err := os.Create(apkPath)
	if err != nil {
		t.Fatal(err)
	}
	zw := zip.NewWriter(f)
	w, err := zw.Create("assets/webui/index.html")
	if err != nil {
		_ = zw.Close()
		_ = f.Close()
		t.Fatal(err)
	}
	if _, err := w.Write([]byte(indexHTML)); err != nil {
		_ = zw.Close()
		_ = f.Close()
		t.Fatal(err)
	}
	if err := zw.Close(); err != nil {
		_ = f.Close()
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
	return apkPath
}

func TestStaticFSServesFontsFromNonZeroOffset(t *testing.T) {
	regularBytes := bytes.Repeat([]byte("R"), 20*1024)
	monoBytes := []byte("synthetic-jetbrains-mono-variable-font")
	erofsBytes := buildTestFontsEROFS(t, map[string][]byte{
		"harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf": regularBytes,
		"jetbrains-mono/JetBrainsMono-Variable.ttf":    monoBytes,
	})

	// Simulate a split APK containing a 16 KiB ELF64 header before the EROFS payload and trailing bytes after it.
	const elfHeaderSize = 0x4000
	splitFile := filepath.Join(t.TempDir(), "split_config.arm64_v8a.apk")
	container := make([]byte, 0, elfHeaderSize+len(erofsBytes)+256)
	container = append(container, bytes.Repeat([]byte{0x7f}, elfHeaderSize)...)
	container = append(container, erofsBytes...)
	container = append(container, bytes.Repeat([]byte{0xaa}, 256)...)
	if err := os.WriteFile(splitFile, container, 0o600); err != nil {
		t.Fatal(err)
	}

	apkPath := buildTestBaseAPK(t, "<!doctype html><title>webui</title>")
	staticFS := newAPKStaticFS(apkPath, splitFile, elfHeaderSize, int64(len(erofsBytes)))
	t.Cleanup(func() {
		if err := staticFS.Close(); err != nil {
			t.Fatalf("Close(): %v", err)
		}
	})

	e := echo.New()
	staticFS.register(e)

	req := httptest.NewRequest(http.MethodGet, "/__rosetta_fonts/JetBrainsMono-Variable.ttf", nil)
	req.Header.Set("Origin", "http://127.0.0.1:3552")
	rec := httptest.NewRecorder()
	e.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("mono status = %d, want 200", rec.Code)
	}
	if !bytes.Equal(rec.Body.Bytes(), monoBytes) {
		t.Fatalf("mono body mismatch: got %d bytes, want %d", rec.Body.Len(), len(monoBytes))
	}
	if got := rec.Header().Get("Content-Type"); got != "font/ttf" {
		t.Fatalf("Content-Type = %q, want font/ttf", got)
	}
	if got := rec.Header().Get("Cache-Control"); got != "public, max-age=31536000, immutable" {
		t.Fatalf("Cache-Control = %q", got)
	}
	if got := rec.Header().Get("Access-Control-Allow-Origin"); got != "http://127.0.0.1:3552" {
		t.Fatalf("ACAO = %q", got)
	}

	req = httptest.NewRequest(http.MethodGet, "/__rosetta_fonts/HarmonyOS_Sans_SC_Regular.ttf", nil)
	rec = httptest.NewRecorder()
	e.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !bytes.Equal(rec.Body.Bytes(), regularBytes) {
		t.Fatalf("regular font status=%d len=%d, want 200 and %d bytes", rec.Code, rec.Body.Len(), len(regularBytes))
	}

	// SPA assets remain served from base.apk independently of the split font file.
	req = httptest.NewRequest(http.MethodGet, "/", nil)
	rec = httptest.NewRecorder()
	e.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || rec.Body.String() != "<!doctype html><title>webui</title>" {
		t.Fatalf("index status=%d body=%q", rec.Code, rec.Body.String())
	}

	for _, missing := range []string{
		"/__rosetta_fonts/",
		"/__rosetta_fonts/unknown.ttf",
		"/__rosetta_fonts/../secret",
		"/__rosetta_fonts/HarmonyOS_Sans_SC_Bold.ttf",
	} {
		req = httptest.NewRequest(http.MethodGet, missing, nil)
		rec = httptest.NewRecorder()
		e.ServeHTTP(rec, req)
		if rec.Code != http.StatusNotFound {
			t.Fatalf("%s status = %d, want 404", missing, rec.Code)
		}
	}
}

func TestStaticFSMissingAndInvalidFontsFallbackTo404(t *testing.T) {
	apkPath := buildTestBaseAPK(t, "<html>ok</html>")
	tempFile := filepath.Join(t.TempDir(), "tiny.bin")
	if err := os.WriteFile(tempFile, []byte("not-an-erofs-image"), 0o600); err != nil {
		t.Fatal(err)
	}

	for _, tc := range []struct {
		name   string
		path   string
		offset int64
		length int64
	}{
		{name: "empty-path", path: "", offset: 0, length: 0},
		{name: "missing-file", path: filepath.Join(t.TempDir(), "missing.so"), offset: 0, length: 16384},
		{name: "negative-offset", path: tempFile, offset: -1, length: 4},
		{name: "zero-length", path: tempFile, offset: 0, length: 0},
		{name: "range-past-eof", path: tempFile, offset: 8, length: 64},
	} {
		t.Run(tc.name, func(t *testing.T) {
			staticFS := newAPKStaticFS(apkPath, tc.path, tc.offset, tc.length)
			t.Cleanup(func() {
				if err := staticFS.Close(); err != nil {
					t.Fatalf("Close(): %v", err)
				}
			})
			e := echo.New()
			staticFS.register(e)

			req := httptest.NewRequest(http.MethodGet, "/__rosetta_fonts/JetBrainsMono-Variable.ttf", nil)
			rec := httptest.NewRecorder()
			e.ServeHTTP(rec, req)
			if rec.Code != http.StatusNotFound {
				t.Fatalf("font status = %d, want 404", rec.Code)
			}

			req = httptest.NewRequest(http.MethodGet, "/", nil)
			rec = httptest.NewRecorder()
			e.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK || rec.Body.String() != "<html>ok</html>" {
				t.Fatalf("index status=%d body=%q", rec.Code, rec.Body.String())
			}
		})
	}
}
