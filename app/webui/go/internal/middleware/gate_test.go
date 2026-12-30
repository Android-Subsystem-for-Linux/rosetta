package middleware

import (
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
)

func newGateTestRouter(token string) *echo.Echo {
	e := echo.New()
	e.Pre(NewGateCookieMiddleware(token))
	ok := func(c *echo.Context) error { return c.NoContent(http.StatusOK) }
	e.GET("/api/health", ok)
	e.GET("/api/openapi.json", ok)
	e.GET("/login", ok)
	e.GET("/", ok)
	return e
}

func TestGateCookieMiddleware_RejectsMissingWrongDuplicateAndEmptyToken(t *testing.T) {
	const token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	router := newGateTestRouter(token)

	for _, path := range []string{"/api/health", "/api/openapi.json", "/login", "/", "/nonexistent"} {
		t.Run("missing "+path, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, path, http.NoBody)
			rec := httptest.NewRecorder()
			router.ServeHTTP(rec, req)
			require.Equal(t, http.StatusForbidden, rec.Code)
		})

		t.Run("wrong "+path, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, path, http.NoBody)
			req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: "wrong-token"})
			rec := httptest.NewRecorder()
			router.ServeHTTP(rec, req)
			require.Equal(t, http.StatusForbidden, rec.Code)
		})
	}

	t.Run("duplicate gate cookies rejected", func(t *testing.T) {
		req := httptest.NewRequest(http.MethodGet, "/api/health", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: "wrong"})
		req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: token})
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		require.Equal(t, http.StatusForbidden, rec.Code)
	})

	t.Run("empty expected token fails closed", func(t *testing.T) {
		closedRouter := newGateTestRouter("")
		req := httptest.NewRequest(http.MethodGet, "/api/health", http.NoBody)
		req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: ""})
		rec := httptest.NewRecorder()
		closedRouter.ServeHTTP(rec, req)
		require.Equal(t, http.StatusForbidden, rec.Code)
	})
}

func TestGateCookieMiddleware_AllowsValidCookie(t *testing.T) {
	const token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	router := newGateTestRouter(token)

	for _, path := range []string{"/api/health", "/api/openapi.json", "/login", "/"} {
		t.Run("valid "+path, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, path, http.NoBody)
			req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: token})
			rec := httptest.NewRecorder()
			router.ServeHTTP(rec, req)
			require.Equal(t, http.StatusOK, rec.Code)
		})
	}
}
