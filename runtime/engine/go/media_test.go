package engine

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecMediaAndPolicyAnnotations(t *testing.T) {
	const container = "moby:abcdef0123456789"

	type featureCase struct {
		name              string
		annotation        string
		socketAnnotation  string
		socketRelPath     string
		allowSubcontainer bool
		enableCases       []struct {
			name        string
			annotations map[string]string
			wantAbsent  bool
		}
		unchangedCases []map[string]string
		invalidCases   []map[string]string
	}

	cases := []featureCase{
		{
			name:             "codec",
			annotation:       mountspec.CodecAnnotation,
			socketAnnotation: mountspec.CodecSocketAnnotation,
			socketRelPath:    filepath.Join("run", "codec", "video"),
			enableCases: []struct {
				name        string
				annotations map[string]string
				wantAbsent  bool
			}{
				{
					name:        "standalone",
					annotations: map[string]string{mountspec.CodecAnnotation: "true"},
				},
				{
					name:        "graphics_auto_enable",
					annotations: map[string]string{mountspec.GraphicsAnnotation: "true"},
					wantAbsent:  true,
				},
			},
			unchangedCases: []map[string]string{
				{mountspec.GraphicsAnnotation: "true", mountspec.CodecAnnotation: "false"},
				{mountspec.CodecAnnotation: "false"},
			},
			invalidCases: []map[string]string{
				{mountspec.CodecAnnotation: "yes"},
				{mountspec.GraphicsAnnotation: "true", mountspec.CodecAnnotation: "auto"},
			},
		},
		{
			name:             "camera",
			annotation:       mountspec.CameraAnnotation,
			socketAnnotation: mountspec.CameraSocketAnnotation,
			socketRelPath:    filepath.Join("run", "camera", "camera"),
			enableCases: []struct {
				name        string
				annotations map[string]string
				wantAbsent  bool
			}{
				{
					name:        "standalone",
					annotations: map[string]string{mountspec.CameraAnnotation: "true"},
				},
			},
			unchangedCases: []map[string]string{
				{mountspec.CameraAnnotation: "false"},
				{mountspec.GraphicsAnnotation: "true"},
			},
			invalidCases: []map[string]string{
				{mountspec.CameraAnnotation: "1"},
			},
		},
		{
			name:              "fonts",
			annotation:        mountspec.FontsAnnotation,
			allowSubcontainer: true,
			unchangedCases: []map[string]string{
				nil,
				{mountspec.FontsAnnotation: "true"},
				{mountspec.FontsAnnotation: "false"},
				{mountspec.GraphicsAnnotation: "true"},
				{mountspec.GraphicsAnnotation: "true", mountspec.FontsAnnotation: "false"},
			},
			invalidCases: []map[string]string{
				{mountspec.FontsAnnotation: ""},
				{mountspec.FontsAnnotation: "yes"},
				{mountspec.FontsAnnotation: "1"},
				{mountspec.FontsAnnotation: "auto"},
			},
		},
		{
			name:              "ca-certs",
			annotation:        mountspec.CACertsAnnotation,
			allowSubcontainer: true,
			unchangedCases: []map[string]string{
				nil,
				{mountspec.CACertsAnnotation: "true"},
				{mountspec.CACertsAnnotation: "false"},
			},
			invalidCases: []map[string]string{
				{mountspec.CACertsAnnotation: "yes"},
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			dataDir := t.TempDir()
			wantSock := ""
			if tc.socketRelPath != "" {
				wantSock = filepath.Join(dataDir, tc.socketRelPath)
			}

			for _, ec := range tc.enableCases {
				out := mustSentrySpec(t, specs.Spec{
					Version:     "1.0.2",
					Annotations: ec.annotations,
				}, dataDir, container)
				if _, err := os.Stat(filepath.Dir(wantSock)); err != nil {
					t.Fatalf("%s (%s): directory not created: %v", tc.name, ec.name, err)
				}
				if got := out.Annotations[tc.socketAnnotation]; got != wantSock {
					t.Fatalf("%s (%s): %s = %q, want %q", tc.name, ec.name, tc.socketAnnotation, got, wantSock)
				}
				if ec.wantAbsent {
					if got, ok := out.Annotations[tc.annotation]; ok {
						t.Fatalf("%s (%s): must not set %s, got %q", tc.name, ec.name, tc.annotation, got)
					}
				}
			}

			for _, anns := range tc.unchangedCases {
				out := mustSentrySpec(t, specs.Spec{
					Version:     "1.0.2",
					Annotations: anns,
				}, dataDir, container)
				if tc.socketAnnotation != "" {
					if _, ok := out.Annotations[tc.socketAnnotation]; ok {
						t.Fatalf("%s: unexpected %s annotation for %v", tc.name, tc.socketAnnotation, anns)
					}
				} else {
					wantVal, wantOK := anns[tc.annotation]
					gotVal, gotOK := out.Annotations[tc.annotation]
					if gotOK != wantOK || gotVal != wantVal {
						t.Fatalf("%s: annotation mutated for %v: got (%q, %t), want (%q, %t)", tc.name, anns, gotVal, gotOK, wantVal, wantOK)
					}
				}
			}

			for _, anns := range tc.invalidCases {
				raw, err := json.Marshal(specs.Spec{Version: "1.0.2", Annotations: anns})
				if err != nil {
					t.Fatal(err)
				}
				if _, _, err := sentrySpec(raw, dataDir, container); err == nil {
					t.Fatalf("%s: expected error for invalid annotations %v", tc.name, anns)
				}
			}

			if tc.allowSubcontainer {
				subRaw, err := json.Marshal(specs.Spec{
					Version:     "1.0.2",
					Annotations: map[string]string{tc.annotation: "true"},
					Linux: &specs.Linux{
						Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
					},
				})
				if err != nil {
					t.Fatal(err)
				}
				if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); err != nil {
					t.Fatalf("%s: subcontainer %s=true unexpectedly rejected: %v", tc.name, tc.annotation, err)
				}
			} else {
				assertSubcontainerRejected(t, tc.annotation, dataDir)
			}
		})
	}
}

func TestConfigureEngineCACerts(t *testing.T) {
	run := t.TempDir()
	t.Setenv("SSL_CERT_FILE", "")
	t.Setenv("SSL_CERT_DIR", "")

	pemBytes := []byte("-----BEGIN CERTIFICATE-----\nMIIBAQ==\n-----END CERTIFICATE-----\n")
	if err := configureEngineCACerts(run, pemBytes); err != nil {
		t.Fatalf("configureEngineCACerts(valid): %v", err)
	}
	wantFile := filepath.Join(run, "ca-certificates.crt")
	wantDir := filepath.Join(run, "no-ca-cert-dir")
	if os.Getenv("SSL_CERT_FILE") != wantFile || os.Getenv("SSL_CERT_DIR") != wantDir {
		t.Fatalf("env = (%q, %q), want (%q, %q)", os.Getenv("SSL_CERT_FILE"), os.Getenv("SSL_CERT_DIR"), wantFile, wantDir)
	}
	info, err := os.Stat(wantFile)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("stat %s = (%v, %v), want perm 0600", wantFile, info, err)
	}
	if got, err := os.ReadFile(wantFile); err != nil || string(got) != string(pemBytes) {
		t.Fatalf("read %s = (%q, %v)", wantFile, got, err)
	}

	// Empty or invalid PEM removes stale bundle and leaves SSL_CERT_* untouched.
	for _, raw := range [][]byte{nil, []byte("invalid-pem")} {
		if err := os.WriteFile(wantFile, pemBytes, 0o600); err != nil {
			t.Fatal(err)
		}
		t.Setenv("SSL_CERT_FILE", "")
		t.Setenv("SSL_CERT_DIR", "")
		if err := configureEngineCACerts(run, raw); err != nil {
			t.Fatalf("configureEngineCACerts(%q): %v", raw, err)
		}
		if _, err := os.Stat(wantFile); !os.IsNotExist(err) {
			t.Fatalf("stale %s not removed for %q: err=%v", wantFile, raw, err)
		}
		if os.Getenv("SSL_CERT_FILE") != "" || os.Getenv("SSL_CERT_DIR") != "" {
			t.Fatalf("unexpected SSL_CERT_* set for %q", raw)
		}
	}
}

func mustSentrySpec(t *testing.T, in specs.Spec, dataDir, container string) *specs.Spec {
	t.Helper()
	raw, err := json.Marshal(in)
	if err != nil {
		t.Fatal(err)
	}
	out, _, err := sentrySpec(raw, dataDir, container)
	if err != nil {
		t.Fatalf("sentrySpec(%v): %v", in.Annotations, err)
	}
	return out
}

func assertSubcontainerRejected(t *testing.T, annotation, dataDir string) {
	t.Helper()
	raw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{annotation: "true"},
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(raw, dataDir, "moby:sub"); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("subcontainer %s err = %v, want ErrNotImplemented", annotation, err)
	}
}
