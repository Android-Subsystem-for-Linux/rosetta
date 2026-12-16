package engine

import (
	"context"
	"crypto/tls"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptrace"
	"net/url"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
)

const (
	probeTimeout   = 15 * time.Second
	probeRepo      = "library/alpine"
	probeReference = "latest"
	manifestAccept = "application/vnd.oci.image.index.v1+json, " +
		"application/vnd.docker.distribution.manifest.list.v2+json, " +
		"application/vnd.oci.image.manifest.v1+json, " +
		"application/vnd.docker.distribution.manifest.v2+json"
)

// RegistryProbeResult reports step-by-step timings and errors for a registry
// connectivity test executed from the engine process.
type RegistryProbeResult struct {
	Target     string              `json:"target"`
	OK         bool                `json:"ok"`
	TotalMs    int64               `json:"totalMs"`
	FailedStep string              `json:"failedStep,omitempty"`
	Error      string              `json:"error,omitempty"`
	Steps      []RegistryProbeStep `json:"steps"`
}

// RegistryProbeStep captures one stage of the registry connectivity check.
type RegistryProbeStep struct {
	Name       string `json:"name"`
	Status     string `json:"status"` // "ok", "error", "skipped"
	DurationMs int64  `json:"durationMs"`
	Detail     string `json:"detail,omitempty"`
}

// ProbeRegistryAsync tests connectivity to target (a mirror URL or registry host)
// from the engine process using the same resolver and egress as image pulls.
// Network and protocol failures are reported inside the returned JSON result;
// invalid input or caller cancellation rejects the completion.
func (d *Daemon) ProbeRegistryAsync(target string, cb goasync.StringCompletion) goasync.CancelHandle {
	return goasync.RunString(cb, func(ctx context.Context) (string, error) {
		insecure := loadInsecureRegistries(d.configFile)
		res, err := probeRegistry(ctx, target, insecure, nil)
		if err != nil {
			return "", err
		}
		encoded, err := json.Marshal(res)
		if err != nil {
			return "", fmt.Errorf("engine: encoding probe result: %w", err)
		}
		return string(encoded), nil
	})
}

func loadInsecureRegistries(configFile string) []string {
	if configFile == "" {
		return nil
	}
	raw, err := os.ReadFile(configFile)
	if err != nil {
		return nil
	}
	var cfg struct {
		InsecureRegistries []string `json:"insecure-registries"`
	}
	if err := json.Unmarshal(raw, &cfg); err != nil {
		return nil
	}
	return cfg.InsecureRegistries
}

func normalizeRegistryTarget(raw string) (*url.URL, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return nil, errors.New("engine: registry target is empty")
	}
	if !strings.Contains(trimmed, "://") {
		trimmed = "https://" + trimmed
	}
	parsed, err := url.Parse(trimmed)
	if err != nil {
		return nil, fmt.Errorf("engine: invalid registry target %q: %w", raw, err)
	}
	if parsed.Scheme != "http" && parsed.Scheme != "https" {
		return nil, fmt.Errorf("engine: unsupported registry scheme %q in %q", parsed.Scheme, raw)
	}
	if parsed.Host == "" {
		return nil, fmt.Errorf("engine: missing host in registry target %q", raw)
	}
	hostLower := strings.ToLower(parsed.Host)
	if hostLower == "docker.io" || hostLower == "index.docker.io" {
		parsed.Host = "registry-1.docker.io"
	}
	parsed.Path = ""
	parsed.RawQuery = ""
	parsed.Fragment = ""
	return parsed, nil
}

func isInsecureHost(host string, insecure []string) bool {
	hostLower := strings.ToLower(host)
	hostname := strings.ToLower(stripPort(host))
	for _, entry := range insecure {
		e := strings.ToLower(strings.TrimSpace(entry))
		if e == "" {
			continue
		}
		if e == hostLower || e == hostname {
			return true
		}
		if _, cidr, err := net.ParseCIDR(e); err == nil {
			if ip := net.ParseIP(hostname); ip != nil && cidr.Contains(ip) {
				return true
			}
		}
	}
	return false
}

func stripPort(host string) string {
	h, _, err := net.SplitHostPort(host)
	if err != nil {
		return host
	}
	return h
}

type probeTimings struct {
	mu       sync.Mutex
	dnsStart time.Time
	dnsDur   time.Duration
	dnsInfo  string
	dnsErr   error
	dnsSeen  bool

	tcpStart time.Time
	tcpDur   time.Duration
	tcpAddr  string
	tcpErr   error
	tcpSeen  bool

	tlsStart time.Time
	tlsDur   time.Duration
	tlsInfo  string
	tlsErr   error
	tlsSeen  bool
}

func (p *probeTimings) trace() *httptrace.ClientTrace {
	return &httptrace.ClientTrace{
		DNSStart: func(httptrace.DNSStartInfo) {
			p.mu.Lock()
			p.dnsStart = time.Now()
			p.mu.Unlock()
		},
		DNSDone: func(info httptrace.DNSDoneInfo) {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.dnsSeen = true
			if !p.dnsStart.IsZero() {
				p.dnsDur = time.Since(p.dnsStart)
			}
			p.dnsErr = info.Err
			if len(info.Addrs) > 0 {
				ips := make([]string, 0, len(info.Addrs))
				for _, a := range info.Addrs {
					ips = append(ips, a.IP.String())
				}
				p.dnsInfo = strings.Join(ips, ", ")
			}
		},
		ConnectStart: func(_, addr string) {
			p.mu.Lock()
			p.tcpStart = time.Now()
			p.tcpAddr = addr
			p.mu.Unlock()
		},
		ConnectDone: func(_, addr string, err error) {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.tcpSeen = true
			if !p.tcpStart.IsZero() {
				p.tcpDur = time.Since(p.tcpStart)
			}
			p.tcpAddr = addr
			p.tcpErr = err
		},
		TLSHandshakeStart: func() {
			p.mu.Lock()
			p.tlsStart = time.Now()
			p.mu.Unlock()
		},
		TLSHandshakeDone: func(state tls.ConnectionState, err error) {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.tlsSeen = true
			if !p.tlsStart.IsZero() {
				p.tlsDur = time.Since(p.tlsStart)
			}
			p.tlsErr = err
			if err == nil {
				p.tlsInfo = tls.VersionName(state.Version)
			}
		},
	}
}

func probeRegistry(
	parent context.Context,
	rawTarget string,
	insecureRegistries []string,
	baseTransport *http.Transport,
) (RegistryProbeResult, error) {
	u, err := normalizeRegistryTarget(rawTarget)
	if err != nil {
		return RegistryProbeResult{}, err
	}
	res := RegistryProbeResult{Target: u.String()}
	totalStart := time.Now()
	defer func() { res.TotalMs = time.Since(totalStart).Milliseconds() }()

	ctx, cancel := context.WithTimeout(parent, probeTimeout)
	defer cancel()

	transport := newProbeTransport(baseTransport, u.Host, insecureRegistries)
	defer transport.CloseIdleConnections()

	client := &http.Client{Transport: transport}

	// Step 1–4: DNS, TCP, TLS, and /v2/ ping.
	timings := &probeTimings{}
	v2URL := u.String() + "/v2/"
	v2Req, err := http.NewRequestWithContext(httptrace.WithClientTrace(ctx, timings.trace()), http.MethodGet, v2URL, nil)
	if err != nil {
		return RegistryProbeResult{}, err
	}
	v2Start := time.Now()
	v2Resp, v2Err := client.Do(v2Req)
	v2Dur := time.Since(v2Start)

	res.Steps = appendTransportSteps(res.Steps, timings, u)
	if v2Err != nil {
		if parent.Err() != nil {
			return RegistryProbeResult{}, parent.Err()
		}
		failStep := classifyTransportFailure(timings)
		res.FailedStep = failStep
		res.Error = v2Err.Error()
		if failStep == "v2" {
			res.Steps = append(res.Steps, RegistryProbeStep{
				Name: "v2", Status: "error", DurationMs: v2Dur.Milliseconds(), Detail: v2Err.Error(),
			})
		}
		return res, nil
	}
	_, _ = io.Copy(io.Discard, io.LimitReader(v2Resp.Body, 64<<10))
	_ = v2Resp.Body.Close()

	wwwAuth := v2Resp.Header.Get("Www-Authenticate")
	switch {
	case v2Resp.StatusCode == http.StatusOK:
		res.Steps = append(res.Steps, RegistryProbeStep{
			Name: "v2", Status: "ok", DurationMs: v2Dur.Milliseconds(), Detail: "200 OK",
		})
	case v2Resp.StatusCode == http.StatusUnauthorized && wwwAuth != "":
		res.Steps = append(res.Steps, RegistryProbeStep{
			Name: "v2", Status: "ok", DurationMs: v2Dur.Milliseconds(), Detail: "401 challenge",
		})
	default:
		msg := fmt.Sprintf("HTTP %d from /v2/", v2Resp.StatusCode)
		res.Steps = append(res.Steps, RegistryProbeStep{
			Name: "v2", Status: "error", DurationMs: v2Dur.Milliseconds(), Detail: msg,
		})
		res.FailedStep = "v2"
		res.Error = msg
		return res, nil
	}

	// Step 5: Bearer token authentication if requested by /v2/.
	token, authStep, authErr := fetchProbeToken(ctx, baseTransport, insecureRegistries, wwwAuth)
	if authErr != nil && parent.Err() != nil {
		return RegistryProbeResult{}, parent.Err()
	}
	res.Steps = append(res.Steps, authStep)
	if authErr != nil {
		res.FailedStep = "auth"
		res.Error = authErr.Error()
		return res, nil
	}

	// Step 6: Manifest HEAD probe for library/alpine:latest.
	manifestStep, manifestErr := fetchProbeManifest(ctx, client, u.String(), token)
	if manifestErr != nil && parent.Err() != nil {
		return RegistryProbeResult{}, parent.Err()
	}
	res.Steps = append(res.Steps, manifestStep)
	if manifestErr != nil {
		res.FailedStep = "manifest"
		res.Error = manifestErr.Error()
		return res, nil
	}

	res.OK = true
	return res, nil
}

func appendTransportSteps(steps []RegistryProbeStep, t *probeTimings, u *url.URL) []RegistryProbeStep {
	t.mu.Lock()
	defer t.mu.Unlock()

	if t.dnsSeen {
		step := RegistryProbeStep{Name: "dns", DurationMs: t.dnsDur.Milliseconds(), Detail: t.dnsInfo}
		if t.dnsErr != nil {
			step.Status = "error"
			step.Detail = t.dnsErr.Error()
		} else {
			step.Status = "ok"
		}
		steps = append(steps, step)
	} else if net.ParseIP(stripPort(u.Host)) != nil {
		steps = append(steps, RegistryProbeStep{Name: "dns", Status: "skipped", Detail: "IP literal"})
	}

	if t.tcpSeen {
		step := RegistryProbeStep{Name: "tcp", DurationMs: t.tcpDur.Milliseconds(), Detail: t.tcpAddr}
		if t.tcpErr != nil {
			step.Status = "error"
			step.Detail = t.tcpErr.Error()
		} else {
			step.Status = "ok"
		}
		steps = append(steps, step)
	}

	if u.Scheme == "http" {
		steps = append(steps, RegistryProbeStep{Name: "tls", Status: "skipped", Detail: "plain HTTP"})
	} else if t.tlsSeen {
		step := RegistryProbeStep{Name: "tls", DurationMs: t.tlsDur.Milliseconds(), Detail: t.tlsInfo}
		if t.tlsErr != nil {
			step.Status = "error"
			step.Detail = t.tlsErr.Error()
		} else {
			step.Status = "ok"
		}
		steps = append(steps, step)
	}
	return steps
}

func classifyTransportFailure(t *probeTimings) string {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.dnsErr != nil {
		return "dns"
	}
	if t.tcpErr != nil {
		return "tcp"
	}
	if t.tlsErr != nil {
		return "tls"
	}
	return "v2"
}

func newProbeTransport(baseTransport *http.Transport, host string, insecureRegistries []string) *http.Transport {
	var transport *http.Transport
	if baseTransport != nil {
		transport = baseTransport.Clone()
	} else {
		transport = http.DefaultTransport.(*http.Transport).Clone()
	}
	transport.DisableKeepAlives = true
	if isInsecureHost(host, insecureRegistries) {
		if transport.TLSClientConfig == nil {
			transport.TLSClientConfig = &tls.Config{}
		}
		transport.TLSClientConfig.InsecureSkipVerify = true
	}
	return transport
}

func fetchProbeToken(ctx context.Context, baseTransport *http.Transport, insecureRegistries []string, wwwAuth string) (string, RegistryProbeStep, error) {
	if wwwAuth == "" {
		return "", RegistryProbeStep{Name: "auth", Status: "skipped", Detail: "anonymous"}, nil
	}
	realm, params, ok := parseBearerChallenge(wwwAuth)
	if !ok {
		return "", RegistryProbeStep{Name: "auth", Status: "skipped", Detail: "non-bearer"}, nil
	}
	tokenURL, err := url.Parse(realm)
	if err != nil {
		return "", RegistryProbeStep{Name: "auth", Status: "error", Detail: err.Error()}, err
	}
	q := tokenURL.Query()
	if svc := params["service"]; svc != "" {
		q.Set("service", svc)
	}
	q.Set("scope", "repository:"+probeRepo+":pull")
	tokenURL.RawQuery = q.Encode()

	transport := newProbeTransport(baseTransport, tokenURL.Host, insecureRegistries)
	defer transport.CloseIdleConnections()
	client := &http.Client{Transport: transport}

	req, err := http.NewRequestWithContext(ctx, http.MethodGet, tokenURL.String(), nil)
	if err != nil {
		return "", RegistryProbeStep{Name: "auth", Status: "error", Detail: err.Error()}, err
	}
	req.Header.Set("Accept", "application/json")

	start := time.Now()
	resp, err := client.Do(req)
	dur := time.Since(start)
	if err != nil {
		return "", RegistryProbeStep{Name: "auth", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 256<<10))
	_ = resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		err = fmt.Errorf("token endpoint returned HTTP %d", resp.StatusCode)
		return "", RegistryProbeStep{Name: "auth", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	var payload struct {
		Token       string `json:"token"`
		AccessToken string `json:"access_token"`
	}
	if err := json.Unmarshal(body, &payload); err != nil {
		return "", RegistryProbeStep{Name: "auth", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	tok := payload.Token
	if tok == "" {
		tok = payload.AccessToken
	}
	if tok == "" {
		err = errors.New("token endpoint returned empty token")
		return "", RegistryProbeStep{Name: "auth", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	return tok, RegistryProbeStep{Name: "auth", Status: "ok", DurationMs: dur.Milliseconds(), Detail: "200 Bearer"}, nil
}

func parseBearerChallenge(header string) (string, map[string]string, bool) {
	trimmed := strings.TrimSpace(header)
	if len(trimmed) < 7 || !strings.EqualFold(trimmed[:7], "bearer ") {
		return "", nil, false
	}
	rest := trimmed[7:]
	params := make(map[string]string)
	for len(rest) > 0 {
		rest = strings.TrimLeft(rest, " ,")
		eq := strings.IndexByte(rest, '=')
		if eq <= 0 {
			break
		}
		key := strings.ToLower(strings.TrimSpace(rest[:eq]))
		rest = rest[eq+1:]
		var val string
		if strings.HasPrefix(rest, `"`) {
			rest = rest[1:]
			end := strings.IndexByte(rest, '"')
			if end < 0 {
				val = rest
				rest = ""
			} else {
				val = rest[:end]
				rest = rest[end+1:]
			}
		} else {
			comma := strings.IndexByte(rest, ',')
			if comma < 0 {
				val = strings.TrimSpace(rest)
				rest = ""
			} else {
				val = strings.TrimSpace(rest[:comma])
				rest = rest[comma+1:]
			}
		}
		params[key] = val
	}
	realm := params["realm"]
	return realm, params, realm != ""
}

func fetchProbeManifest(ctx context.Context, client *http.Client, baseURL, token string) (RegistryProbeStep, error) {
	manifestURL := fmt.Sprintf("%s/v2/%s/manifests/%s", baseURL, probeRepo, probeReference)
	req, err := http.NewRequestWithContext(ctx, http.MethodHead, manifestURL, nil)
	if err != nil {
		return RegistryProbeStep{Name: "manifest", Status: "error", Detail: err.Error()}, err
	}
	req.Header.Set("Accept", manifestAccept)
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	start := time.Now()
	resp, err := client.Do(req)
	dur := time.Since(start)
	if err != nil {
		return RegistryProbeStep{Name: "manifest", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 16<<10))
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		err = fmt.Errorf("manifest HEAD returned HTTP %d", resp.StatusCode)
		return RegistryProbeStep{Name: "manifest", Status: "error", DurationMs: dur.Milliseconds(), Detail: err.Error()}, err
	}
	digest := resp.Header.Get("Docker-Content-Digest")
	detail := "200 OK"
	if digest != "" {
		detail = "200 " + digest
	}
	return RegistryProbeStep{Name: "manifest", Status: "ok", DurationMs: dur.Milliseconds(), Detail: detail}, nil
}
