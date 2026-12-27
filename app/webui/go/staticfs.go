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
	fontsAssetName   = "assets/fonts.erofs"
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

// bundledFontFiles maps public /__rosetta_fonts/<name> paths to EROFS entries inside assets/fonts.erofs.
var bundledFontFiles = map[string]string{
	"HarmonyOS_Sans_SC_Regular.ttf":     "harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf",
	"HarmonyOS_Sans_SC_Medium.ttf":      "harmonyos-sans/HarmonyOS_Sans_SC_Medium.ttf",
	"HarmonyOS_Sans_SC_Bold.ttf":        "harmonyos-sans/HarmonyOS_Sans_SC_Bold.ttf",
	"HarmonyOS_Sans_Regular_Italic.ttf": "harmonyos-sans/HarmonyOS_Sans_Regular_Italic.ttf",
	"HarmonyOS_Sans_Medium_Italic.ttf":  "harmonyos-sans/HarmonyOS_Sans_Medium_Italic.ttf",
	"HarmonyOS_Sans_Bold_Italic.ttf":    "harmonyos-sans/HarmonyOS_Sans_Bold_Italic.ttf",
	"JetBrainsMono-Variable.ttf":        "jetbrains-mono/JetBrainsMono-Variable.ttf",
}

// apkStaticFS lazily opens base.apk once to serve assets/webui/* and
// /__rosetta_fonts/* from the ZIP_STORED assets/fonts.erofs entry.
type apkStaticFS struct {
	apkPath string

	once        sync.Once
	openErr     error
	zipR        *zip.ReadCloser
	fontsCloser io.Closer
	webFS       fs.FS
	fontsFS     fs.FS
}

func newAPKStaticFS(apkPath string) *apkStaticFS {
	return &apkStaticFS{apkPath: apkPath}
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

		fontsFS, fontsCloser, err := openFontsFS(a.apkPath, fontsAssetName, zr)
		if err != nil {
			// Fonts are optional only for unit tests using synthetic APKs without fonts.erofs.
			a.fontsFS = nil
		} else {
			a.fontsFS = fontsFS
			a.fontsCloser = fontsCloser
		}
	})
	return a.openErr
}

func (a *apkStaticFS) Close() error {
	var firstErr error
	if a.fontsCloser != nil {
		firstErr = a.fontsCloser.Close()
		a.fontsCloser = nil
	}
	if a.zipR != nil {
		if err := a.zipR.Close(); firstErr == nil {
			firstErr = err
		}
		a.zipR = nil
	}
	return firstErr
}

func (a *apkStaticFS) register(e *echo.Echo) {
	e.GET(fontsURLPrefix+"*", a.serveFont)
	e.HEAD(fontsURLPrefix+"*", a.serveFont)
	e.RouteNotFound("/*", a.serveSPA)
	e.GET("/*", a.serveSPA)
}

func (a *apkStaticFS) serveFont(c *echo.Context) error {
	if err := a.init(); err != nil {
		return c.NoContent(http.StatusNotFound)
	}
	if a.fontsFS == nil {
		return c.NoContent(http.StatusNotFound)
	}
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
	data, err := fs.ReadFile(a.fontsFS, erofsPath)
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

// openFontsFS opens the ZIP_STORED EROFS image at entryName inside apkPath using a SectionReader.
func openFontsFS(apkPath, entryName string, zr *zip.ReadCloser) (fs.FS, io.Closer, error) {
	for _, f := range zr.File {
		if f.Name != entryName {
			continue
		}
		if f.Method != zip.Store {
			return nil, nil, fmt.Errorf("font image %s is compressed (method %d), expected ZIP_STORED", entryName, f.Method)
		}
		offset, err := f.DataOffset()
		if err != nil {
			return nil, nil, fmt.Errorf("font image %s data offset: %w", entryName, err)
		}
		// Keep a dedicated *os.File open for random-access EROFS reads.
		file, err := os.Open(apkPath)
		if err != nil {
			return nil, nil, err
		}
		sr := io.NewSectionReader(file, offset, int64(f.UncompressedSize64))
		img, err := goerofs.Open(sr)
		if err != nil {
			_ = file.Close()
			return nil, nil, fmt.Errorf("open erofs %s: %w", entryName, err)
		}
		return img, file, nil
	}
	return nil, nil, fs.ErrNotExist
}
