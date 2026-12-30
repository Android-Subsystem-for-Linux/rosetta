package middleware

import (
	"crypto/subtle"
	"net/http"

	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
)

// NewGateCookieMiddleware enforces a 256-bit loopback gate cookie on every HTTP request
// before routing, isolating the embedded WebUI server from other apps on the same device.
func NewGateCookieMiddleware(expectedToken string) echo.MiddlewareFunc {
	expected := []byte(expectedToken)
	return func(next echo.HandlerFunc) echo.HandlerFunc {
		return func(c *echo.Context) error {
			if len(expected) == 0 {
				return c.JSON(http.StatusForbidden, map[string]any{
					"success": false,
					"error":   "Forbidden",
				})
			}

			var matched string
			count := 0
			for _, ck := range c.Request().Cookies() {
				if ck.Name == cookie.GateCookieName {
					matched = ck.Value
					count++
				}
			}
			if count != 1 || subtle.ConstantTimeCompare([]byte(matched), expected) != 1 {
				return c.JSON(http.StatusForbidden, map[string]any{
					"success": false,
					"error":   "Forbidden",
				})
			}
			return next(c)
		}
	}
}
