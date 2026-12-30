package middleware

import (
	"context"
	"log/slog"
	"net/url"
	"strings"

	"github.com/labstack/echo/v5"
	"github.com/labstack/echo/v5/middleware"

	kit "kit.getarcane.app"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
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
			if u, err := url.Parse(appURL); err == nil && u.Host != "" {
				origins = append(origins, u.Scheme+"://"+u.Host)
			} else if err != nil {
				slog.WarnContext(ctx, "Failed to parse WEBUI_APP_URL for CORS origins", "url", appURL, "error", err)
			}
		}
	}

	origins = kit.Unique(origins)
	if len(origins) == 0 {
		// Echo treats an empty AllowOrigins slice as wildcard "*"; fail closed with an unroutable origin.
		return []string{"http://127.0.0.1:0"}
	}
	return origins
}
