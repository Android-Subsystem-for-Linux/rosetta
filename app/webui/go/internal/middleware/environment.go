package middleware

import (
	"cmp"
	"net/http"
	"strings"

	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
)

const environmentsPathMarker = "/agents/"

// NewLocalEnvironmentGuardMiddleware enforces the local-only environment contract:
// any /api/agents/{id}/... route targeting an environment other than localID ("0")
// fails closed with 404 Not Found.
func NewLocalEnvironmentGuardMiddleware(localID, paramName string) echo.MiddlewareFunc {
	return func(next echo.HandlerFunc) echo.HandlerFunc {
		return func(c *echo.Context) error {
			req := c.Request()
			if _, ok := httpx.EnvironmentScopeFromContext(req.Context()); ok {
				return next(c)
			}

			_, rest, hasMarker := strings.Cut(req.URL.Path, environmentsPathMarker)
			pathEnvID, _, _ := strings.Cut(rest, "/")
			envID := cmp.Or(c.Param(paramName), pathEnvID)
			if !hasMarker || envID == "" || envID == localID {
				return next(c)
			}

			return c.JSON(http.StatusNotFound, map[string]any{
				"success": false,
				"data":    map[string]any{"error": "Environment not found"},
			})
		}
	}
}
