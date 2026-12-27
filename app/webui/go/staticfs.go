package webui

import (
	"archive/zip"
	"bytes"
	"fmt"
	"io"
	"io/fs"
	"mime"
	"net/http"
	"net/url"
	"os"
	"path"
	"strings"
	"sync"

	goerofs "github.com/erofs/go-erofs"
	"github.com/labstack/echo/v5"
)

const (
	webUIAssetPrefix = "assets/webui"
	fontsURLPrefix   = "/__rosetta_fonts/"
)

var staticMimeByExt = map[string]string{
	".js":          "text/javascript; charset=utf-8",
	".mjs":         "text/javascript; charset=utf-8",
	".css":         "text/css; charset=utf-8",
	".html":        "text/html; charset=utf-8",
	".json":        "application/json; charset=utf-8",
	".webmanifest": "application/json; charset=utf-8",
	".svg":         "image/svg+xml",
	".wasm":        "application/wasm",
	".woff2":       "font/woff2",
	".ttf":         "font/ttf",
	".png":         "image/png",
	".webp":        "image/webp",
	".avif":        "image/avif",
	".ico":         "image/x-icon",
	".txt":         "text/plain; charset=utf-8",
}

// bundledFontFiles maps public /__rosetta_fonts/<name> paths to EROFS entries inside fonts.erofs.
var bundledFontFiles = map[string]string{
	"HarmonyOS_Sans_SC_Regular.ttf":     "harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf",
	"HarmonyOS_Sans_SC_Medium.ttf":      "harmonyos-sans/HarmonyOS_Sans_SC_Medium.ttf",
	"HarmonyOS_Sans_SC_Bold.ttf":        "harmonyos-sans/HarmonyOS_Sans_SC_Bold.ttf",
	"HarmonyOS_Sans_Regular_Italic.ttf": "harmonyos-sans/HarmonyOS_Sans_Regular_Italic.ttf",
	"HarmonyOS_Sans_Medium_Italic.ttf":  "harmonyos-sans/HarmonyOS_Sans_Medium_Italic.ttf",
	"HarmonyOS_Sans_Bold_Italic.ttf":    "harmonyos-sans/HarmonyOS_Sans_Bold_Italic.ttf",
	"JetBrainsMono-Variable.ttf":        "jetbrains-mono/JetBrainsMono-Variable.ttf",
}

// apkStaticFS lazily opens base.apk for assets/webui/* and reads /__rosetta_fonts/*
// on demand from the configured (fontsPath, fontsOffset, fontsLength) EROFS slice
// without holding an idle font file descriptor.
type apkStaticFS struct {
	apkPath     string
	fontsPath   string
	fontsOffset int64
	fontsLength int64

	once    sync.Once
	openErr error
	zipR    *zip.ReadCloser
	webFS   fs.FS
}

func newAPKStaticFS(apkPath, fontsPath string, fontsOffset, fontsLength int64) *apkStaticFS {
	return &apkStaticFS{
		apkPath:     apkPath,
		fontsPath:   fontsPath,
		fontsOffset: fontsOffset,
		fontsLength: fontsLength,
	}
}

func (a *apkStaticFS) init() error {
	a.once.Do(func() {
		if a.apkPath == "" {
			a.openErr = fmt.Errorf("webui staticfs: apkPath is empty")
			return
		}
		zr, err := zip.OpenReader(a.apkPath)
		if err != nil {
			a.openErr = fmt.Errorf("webui staticfs: open apk %s: %w", a.apkPath, err)
			return
		}
		a.zipR = zr
		webSub, err := fs.Sub(zr, webUIAssetPrefix)
		if err != nil {
			a.openErr = fmt.Errorf("webui staticfs: sub %s: %w", webUIAssetPrefix, err)
			return
		}
		a.webFS = webSub
	})
	return a.openErr
}

func (a *apkStaticFS) Close() error {
	if a.zipR == nil {
		return nil
	}
	err := a.zipR.Close()
	a.zipR = nil
	return err
}

func (a *apkStaticFS) register(e *echo.Echo) {
	e.GET(fontsURLPrefix+"*", a.serveFont)
	e.HEAD(fontsURLPrefix+"*", a.serveFont)
	e.RouteNotFound("/*", a.serveSPA)
	e.GET("/*", a.serveSPA)
}

func (a *apkStaticFS) serveFont(c *echo.Context) error {
	rel := strings.TrimPrefix(c.Request().URL.Path, fontsURLPrefix)
	clean := path.Clean("/" + rel)
	clean = strings.TrimPrefix(clean, "/")
	if clean == "" || clean == "." {
		return c.NoContent(http.StatusNotFound)
	}
	erofsPath, ok := bundledFontFiles[clean]
	if !ok {
		return c.NoContent(http.StatusNotFound)
	}
	data, err := readFontFromSlice(a.fontsPath, a.fontsOffset, a.fontsLength, erofsPath)
	if err != nil {
		return c.NoContent(http.StatusNotFound)
	}
	contentType := staticMimeType(clean)
	hdr := c.Response().Header()
	hdr.Set("Content-Type", contentType)
	hdr.Set("Cache-Control", "public, max-age=31536000, immutable")
	if origin := c.Request().Header.Get("Origin"); isLoopbackOrigin(origin) {
		hdr.Set("Access-Control-Allow-Origin", origin)
		hdr.Add("Vary", "Origin")
	}
	return c.Blob(http.StatusOK, contentType, data)
}

func isLoopbackOrigin(origin string) bool {
	if origin == "" {
		return false
	}
	u, err := url.Parse(origin)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") {
		return false
	}
	host := u.Hostname()
	return host == "127.0.0.1" || host == "localhost" || host == "::1"
}

func (a *apkStaticFS) serveSPA(c *echo.Context) error {
	reqPath := c.Request().URL.Path
	if strings.HasPrefix(reqPath, "/api/") || reqPath == "/api" {
		return c.JSON(http.StatusNotFound, map[string]any{
			"success": false,
			"error":   "API endpoint not found: " + reqPath,
		})
	}
	if err := a.init(); err != nil {
		return c.String(http.StatusServiceUnavailable, "WebUI assets unavailable")
	}
	clean := strings.TrimPrefix(path.Clean("/"+reqPath), "/")
	if clean == "" || clean == "." {
		return a.serveFile(c, "index.html", "no-cache")
	}
	if f, err := a.webFS.Open(clean); err == nil {
		info, statErr := f.Stat()
		_ = f.Close()
		if statErr == nil && !info.IsDir() {
			cacheControl := "public, max-age=3600"
			if strings.HasPrefix(clean, "_app/immutable/") {
				cacheControl = "public, max-age=31536000, immutable"
			} else if clean == "index.html" {
				cacheControl = "no-cache"
			}
			return a.serveFile(c, clean, cacheControl)
		}
	}
	// Missing hashed bundles under /_app/ must return 404 rather than index.html.
	if strings.HasPrefix(clean, "_app/") {
		return c.NoContent(http.StatusNotFound)
	}
	return a.serveFile(c, "index.html", "no-cache")
}

func (a *apkStaticFS) serveFile(c *echo.Context, name, cacheControl string) error {
	f, err := a.webFS.Open(name)
	if err != nil {
		return c.NoContent(http.StatusNotFound)
	}
	defer func() { _ = f.Close() }()
	data, err := io.ReadAll(f)
	if err != nil {
		return c.NoContent(http.StatusInternalServerError)
	}
	contentType := staticMimeType(name)
	hdr := c.Response().Header()
	hdr.Set("Content-Type", contentType)
	hdr.Set("Cache-Control", cacheControl)
	if c.Request().Method == http.MethodHead {
		hdr.Set("Content-Length", fmt.Sprintf("%d", len(data)))
		return c.NoContent(http.StatusOK)
	}
	return c.Stream(http.StatusOK, contentType, bytes.NewReader(data))
}

func staticMimeType(name string) string {
	ext := strings.ToLower(path.Ext(name))
	if mt, ok := staticMimeByExt[ext]; ok {
		return mt
	}
	if mt := mime.TypeByExtension(ext); mt != "" {
		return mt
	}
	return "application/octet-stream"
}

// readFontFromSlice lazily opens the configured EROFS byte range without holding an idle FD.
func readFontFromSlice(fontsPath string, offset, length int64, erofsPath string) ([]byte, error) {
	if fontsPath == "" {
		return nil, fs.ErrNotExist
	}
	if offset < 0 || length <= 0 {
		return nil, fmt.Errorf("invalid font slice range offset=%d length=%d", offset, length)
	}
	file, err := os.Open(fontsPath)
	if err != nil {
		return nil, err
	}
	defer func() { _ = file.Close() }()
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if offset > info.Size() || length > info.Size()-offset {
		return nil, fmt.Errorf("font slice [%d, +%d) exceeds file size %d", offset, length, info.Size())
	}
	sr := io.NewSectionReader(file, offset, length)
	img, err := goerofs.Open(sr)
	if err != nil {
		return nil, fmt.Errorf("open erofs %s: %w", fontsPath, err)
	}
	return fs.ReadFile(img, erofsPath)
}
