package httpx

import (
	"crypto/tls"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
)

func TestValidateWebSocketOrigin(t *testing.T) {
	tests := []struct {
		name   string
		appURL string
		host   string
		origin string
		tls    bool
		want   bool
	}{
		{
			name:   "empty origin allowed",
			appURL: "https://arcane.example.com",
			host:   "arcane.example.com",
			origin: "",
			want:   true,
		},
		{
			name:   "null origin rejected with scheme-less app URL",
			appURL: "arcane.example.com",
			host:   "backend:3552",
			origin: "null",
			want:   false,
		},
		{
			name:   "null origin rejected with empty app URL",
			appURL: "",
			host:   "arcane.example.com",
			origin: "null",
			want:   false,
		},
		{
			name:   "scheme-less app URL allows https origin behind proxy",
			appURL: "arcane.example.com",
			host:   "backend:3552",
			origin: "https://arcane.example.com",
			want:   true,
		},
		{
			name:   "scheme-less app URL rejects http origin",
			appURL: "arcane.example.com",
			host:   "backend:3552",
			origin: "http://arcane.example.com",
			want:   false,
		},
		{
			name:   "app URL scheme mismatch rejected even when host matches r.Host",
			appURL: "https://arcane.example.com",
			host:   "arcane.example.com",
			origin: "http://arcane.example.com",
			want:   false,
		},
		{
			name:   "protocol-relative origin rejected",
			appURL: "https://arcane.example.com",
			host:   "arcane.example.com",
			origin: "//arcane.example.com",
			want:   false,
		},
		{
			name:   "same host allowed when app URL differs",
			appURL: "http://localhost:3552",
			host:   "192.168.1.10:3552",
			origin: "http://192.168.1.10:3552",
			want:   true,
		},
		{
			name:   "same host rejects http origin over direct TLS",
			appURL: "http://localhost:3552",
			host:   "192.168.1.10:3552",
			origin: "http://192.168.1.10:3552",
			tls:    true,
			want:   false,
		},
		{
			name:   "localhost cross-port rejected",
			appURL: "http://127.0.0.1:3552",
			host:   "127.0.0.1:3552",
			origin: "http://localhost:3000",
			want:   false,
		},
		{
			name:   "localhost alias for 127.0.0.1 rejected",
			appURL: "http://127.0.0.1:3552",
			host:   "127.0.0.1:3552",
			origin: "http://localhost:3552",
			want:   false,
		},
		{
			name:   "unrelated origin rejected",
			appURL: "https://arcane.example.com",
			host:   "arcane.example.com",
			origin: "https://evil.example.com",
			want:   false,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			r := httptest.NewRequest(http.MethodGet, "/ws", http.NoBody)
			r.Host = tt.host
			if tt.origin != "" {
				r.Header.Set("Origin", tt.origin)
			}
			if tt.tls {
				r.TLS = &tls.ConnectionState{}
			}

			got := ValidateWebSocketOrigin(tt.appURL)(r)
			assert.Equal(t, tt.want, got)
		})
	}
}

func TestIsLoopbackHost(t *testing.T) {
	tests := []struct {
		host string
		want bool
	}{
		{"localhost", true},
		{"LOCALHOST:3552", true},
		{"127.0.0.1", true},
		{"127.0.0.1:3552", true},
		{"127.0.0.2:3000", true},
		{"::1", true},
		{"[::1]", true},
		{"[::1]:3552", true},
		{"", false},
		{"127.evil.com", false},
		{"::1:3552", false},
		{"192.168.1.10:3552", false},
		{"evil.example.com", false},
	}

	for _, tt := range tests {
		t.Run(tt.host, func(t *testing.T) {
			assert.Equal(t, tt.want, IsLoopbackHost(tt.host))
		})
	}
}

func TestIsLoopbackOrigin(t *testing.T) {
	tests := []struct {
		origin string
		want   bool
	}{
		{"http://127.0.0.1:3552", true},
		{"https://localhost:3000", true},
		{"http://[::1]:3552", true},
		{"HTTP://LOCALHOST", true},
		{"", false},
		{"ftp://localhost:21", false},
		{"http://127.evil.com", false},
		{"https://evil.example.com", false},
		{"null", false},
	}

	for _, tt := range tests {
		t.Run(tt.origin, func(t *testing.T) {
			assert.Equal(t, tt.want, IsLoopbackOrigin(tt.origin))
		})
	}
}

func TestIsWebSocketUpgradeRequest(t *testing.T) {
	tests := []struct {
		name       string
		connection string
		upgrade    string
		want       bool
	}{
		{"websocket upgrade", "Upgrade", "websocket", true},
		{"case insensitive with token list", "keep-alive, UPGRADE", "WebSocket", true},
		{"plain request", "", "", false},
		{"upgrade to h2c", "Upgrade", "h2c", false},
		{"only upgrade header from reverse proxy", "", "websocket", false},
		{"only connection upgrade from reverse proxy", "upgrade, keep-alive", "", false},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			r := httptest.NewRequest("GET", "/", http.NoBody)
			if tt.connection != "" {
				r.Header.Set("Connection", tt.connection)
			}
			if tt.upgrade != "" {
				r.Header.Set("Upgrade", tt.upgrade)
			}
			{
				got := IsWebSocketUpgradeRequest(r)
				assert.Equal(t, tt.want, got,
					"IsWebSocketUpgradeRequest() = %v, want %v", got, tt.want)
			}
		})
	}
}
