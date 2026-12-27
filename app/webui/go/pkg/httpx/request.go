package httpx

import (
	"cmp"
	"fmt"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
)

type (
	HeaderSetter interface {
		SetHeader(key, value string)
	}
)

func SetJSONStreamHeaders(headers HeaderSetter) {
	headers.SetHeader("Content-Type", "application/x-json-stream")
	SetStreamHeaders(headers)
}

func SetStreamHeaders(headers HeaderSetter) {
	headers.SetHeader("Cache-Control", "no-store, no-cache, must-revalidate")
	headers.SetHeader("Connection", "keep-alive")
	headers.SetHeader("X-Accel-Buffering", "no")
}

func ValidateWebSocketOrigin(appURL string) func(r *http.Request) bool {
	appURLParsed := parseAppURL(appURL)

	return func(r *http.Request) bool {
		origin := r.Header.Get("Origin")
		if origin == "" {
			return true
		}

		originURL, err := url.Parse(origin)
		if err != nil || originURL.Host == "" {
			return false
		}

		originScheme := strings.ToLower(originURL.Scheme)
		if originScheme != "http" && originScheme != "https" {
			return false
		}

		if appURLParsed != nil && strings.EqualFold(originURL.Host, appURLParsed.Host) {
			// Only an http origin against an explicit https app URL is a downgrade; a scheme-less app URL defers to the request host.
			switch {
			case originScheme == "https", strings.EqualFold(appURLParsed.Scheme, "http"):
				return true
			case appURLParsed.Scheme != "":
				return false
			}
		}

		if strings.EqualFold(originURL.Host, r.Host) {
			return r.TLS == nil || originScheme == "https"
		}

		return IsLoopbackHost(originURL.Host) && IsLoopbackHost(r.Host)
	}
}

func parseAppURL(appURL string) *url.URL {
	appURL = strings.TrimSpace(appURL)
	if appURL == "" {
		return nil
	}

	lower := strings.ToLower(appURL)
	if !strings.HasPrefix(lower, "http://") && !strings.HasPrefix(lower, "https://") {
		appURL = "//" + appURL
	}

	parsed, err := url.Parse(appURL)
	if err != nil || parsed.Host == "" {
		return nil
	}

	return parsed
}

func IsWebSocketUpgradeRequest(r *http.Request) bool {
	connection := strings.ToLower(r.Header.Get("Connection"))
	upgrade := strings.ToLower(r.Header.Get("Upgrade"))

	switch {
	case !strings.Contains(connection, "upgrade"):
		return false
	case upgrade != "websocket":
		return false
	default:
		return true
	}
}

// IsLoopbackHost reports whether host (optionally with a port or bracketed IPv6 literal)
// refers to localhost or a loopback IP address.
func IsLoopbackHost(host string) bool {
	host = strings.TrimSpace(host)
	if host == "" {
		return false
	}
	hostOnly := host
	if h, _, err := net.SplitHostPort(host); err == nil {
		hostOnly = h
	} else if strings.HasPrefix(host, "[") && strings.HasSuffix(host, "]") {
		hostOnly = host[1 : len(host)-1]
	}
	if strings.EqualFold(hostOnly, "localhost") {
		return true
	}
	addr, err := netip.ParseAddr(hostOnly)
	return err == nil && addr.IsLoopback()
}

// IsLoopbackOrigin reports whether origin is an http(s) origin targeting a loopback host.
func IsLoopbackOrigin(origin string) bool {
	if origin == "" {
		return false
	}
	u, err := url.Parse(origin)
	if err != nil {
		return false
	}
	scheme := strings.ToLower(u.Scheme)
	if scheme != "http" && scheme != "https" {
		return false
	}
	return IsLoopbackHost(u.Host)
}

func GetIntQueryParam(r *http.Request, name string, required bool) (int, error) {
	q := r.URL.Query()
	if !q.Has(name) || q.Get(name) == "" {
		if required {
			return 0, fmt.Errorf("missing numeric query parameter %s", name)
		}
		return 0, nil
	}
	n, err := strconv.Atoi(q.Get(name))
	if err != nil {
		return 0, fmt.Errorf("invalid numeric query parameter %s: %w", name, err)
	}
	return n, nil
}

func GetClientBaseURL(origin, forwardedHost, forwardedProto, host, appURL string) string {
	if origin != "" {
		return strings.TrimSuffix(origin, "/")
	}

	scheme := "http"
	if u, err := url.Parse(appURL); err == nil && u.Scheme != "" {
		scheme = u.Scheme
	}

	scheme = cmp.Or(forwardedProto, scheme)

	if forwardedHost != "" {
		return fmt.Sprintf("%s://%s", scheme, forwardedHost)
	}

	if host != "" {
		return fmt.Sprintf("%s://%s", scheme, host)
	}

	return strings.TrimSuffix(appURL, "/")
}
