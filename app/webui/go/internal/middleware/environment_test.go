package middleware

import (
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
)

func TestLocalEnvironmentGuardMiddleware(t *testing.T) {
	router := echo.New()
	api := router.Group("/api")
	api.Use(NewLocalEnvironmentGuardMiddleware("0", "id"))
	api.GET("/agents", func(c *echo.Context) error {
		return c.JSON(http.StatusOK, map[string]any{"success": true})
	})
	api.GET("/agents/:id/containers", func(c *echo.Context) error {
		return c.JSON(http.StatusOK, map[string]any{"success": true, "id": c.Param("id")})
	})

	t.Run("allows environment list", func(t *testing.T) {
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/agents", http.NoBody))
		assert.Equal(t, http.StatusOK, rec.Code)
	})

	t.Run("allows local environment 0", func(t *testing.T) {
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/agents/0/containers", http.NoBody))
		assert.Equal(t, http.StatusOK, rec.Code)
	})

	t.Run("rejects unknown remote environment ID", func(t *testing.T) {
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/agents/remote-1/containers", http.NoBody))
		assert.Equal(t, http.StatusNotFound, rec.Code)
		assert.Contains(t, rec.Body.String(), "Environment not found")
	})

	t.Run("allows multi-environment aggregate scope", func(t *testing.T) {
		aggRouter := echo.New()
		aggRouter.Pre(func(next echo.HandlerFunc) echo.HandlerFunc {
			return func(c *echo.Context) error {
				req := c.Request()
				c.SetRequest(req.WithContext(httpx.WithEnvironmentScope(req.Context(), &httpx.EnvironmentScope{IDs: []string{"0"}})))
				return next(c)
			}
		})
		aggAPI := aggRouter.Group("/api")
		aggAPI.Use(NewLocalEnvironmentGuardMiddleware("0", "id"))
		aggAPI.GET("/agents/:id/containers", func(c *echo.Context) error {
			return c.JSON(http.StatusOK, map[string]any{"success": true})
		})
		rec := httptest.NewRecorder()
		aggRouter.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/agents/all/containers", http.NoBody))
		assert.Equal(t, http.StatusOK, rec.Code)
	})
}
