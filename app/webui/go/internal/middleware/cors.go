package middleware

import (
	"context"
	"log/slog"
	"net"
	"net/url"
	"strings"

	"github.com/labstack/echo/v5"
	"github.com/labstack/echo/v5/middleware"

	kit "kit.getarcane.app"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
)

type CORSMiddleware struct {
	cfg           *config.Config
	customOrigins []string
}

func NewCORSMiddleware(cfg *config.Config) *CORSMiddleware {
	return &CORSMiddleware{cfg: cfg}
}

func (m *CORSMiddleware) Add() echo.MiddlewareFunc {
	return middleware.CORSWithConfig(middleware.CORSConfig{
		AllowOrigins:     deriveAllowedOrigins(m.cfg, m.customOrigins),
		AllowCredentials: true,
		AllowMethods:     []string{"GET", "POST", "PUT", "DELETE", "OPTIONS", "PATCH", "HEAD"},
		AllowHeaders: []string{
			"Authorization",
			"Content-Type",
			"X-CSRF-Token",
			"X-Requested-With",
			"Accept",
			"Accept-Language",
			"Accept-Encoding",
			"User-Agent",
			"Cache-Control",
			"Origin",
			"Referer",
			HeaderAgentToken,
			"X-API-Key",
		},
		ExposeHeaders: []string{
			"Content-Length",
			"Content-Type",
			"X-Total-Count",
			"X-Page",
			"X-Per-Page",
		},
		MaxAge: 300,
	})
}

func deriveAllowedOrigins(cfg *config.Config, custom []string) []string {
	ctx := context.Background() //nolint:forbidigo // Middleware configuration is derived at startup without a request context.
	if len(custom) > 0 {
		return kit.Unique(custom)
	}

	var origins []string
	if cfg != nil {
		appURL := cfg.GetAppURL()
		if appURL != "" {
			if !strings.HasPrefix(appURL, "http://") && !strings.HasPrefix(appURL, "https://") {
				appURL = "https://" + appURL
			}
			if u, err := url.Parse(appURL); err == nil {
				origins = append(origins, u.Scheme+"://"+u.Host)
				// Allow 127.0.0.1, localhost, and ::1 equivalents for adb forward and WebView parity.
				if httpx.IsLoopbackHost(u.Host) {
					host, port, splitErr := net.SplitHostPort(u.Host)
					if splitErr != nil {
						host = strings.Trim(u.Host, "[]")
					}
					for _, alt := range []string{"127.0.0.1", "localhost", "::1"} {
						if strings.EqualFold(alt, host) {
							continue
						}
						switch {
						case port != "":
							origins = append(origins, u.Scheme+"://"+net.JoinHostPort(alt, port))
						case strings.Contains(alt, ":"):
							origins = append(origins, u.Scheme+"://["+alt+"]")
						default:
							origins = append(origins, u.Scheme+"://"+alt)
						}
					}
				}
			} else {
				slog.WarnContext(ctx, "Failed to parse WEBUI_APP_URL for CORS origins", "url", appURL, "error", err)
			}
		}
	}

	if cfg == nil || cfg.Environment != "production" {
		origins = append(origins,
			"http://localhost:3000", "http://127.0.0.1:3000",
			"http://localhost:3552", "http://127.0.0.1:3552",
		)
	}

	origins = kit.Unique(origins)
	if len(origins) == 0 {
		if cfg != nil && cfg.Environment == "production" {
			return []string{"http://127.0.0.1:3552", "http://localhost:3552"}
		}
		return []string{"http://localhost:3000"}
	}
	return origins
}
