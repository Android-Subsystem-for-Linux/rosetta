//go:build (linux || android) && arm64

package boot

import (
	"slices"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/xta64"
)

func elfHeader(class byte, osabi byte, typ uint16, machine uint16) []byte {
	hdr := make([]byte, 256)
	hdr[0], hdr[1], hdr[2], hdr[3] = 0x7f, 'E', 'L', 'F'
	hdr[4] = class
	hdr[5] = 1 // ELFDATA2LSB
	hdr[6] = 1 // EV_CURRENT
	hdr[7] = osabi
	hdr[16] = byte(typ)
	hdr[17] = byte(typ >> 8)
	hdr[18] = byte(machine)
	hdr[19] = byte(machine >> 8)
	return hdr
}

func TestInstallSystemFormatsXta64(t *testing.T) {
	registry := binfmt.NewRegistry()
	installSystemFormats(registry)

	wantEnv := []string{
		"BOX64_RCFILE=" + xta64.ConfigPath,
		"BOX64_DYNACACHE=1",
		"BOX64_DYNACACHE_FOLDER=" + xta64.Box64CachePath,
	}

	positive := []struct {
		name    string
		header  []byte
		binPath string
	}{
		{"x64_exec", elfHeader(2, 0, 2, 0x3e), "/bin/x64_exec"},
		{"x64_pie_gnu_abi", elfHeader(2, 3, 3, 0x3e), "/bin/x64_pie"},
		{"x86_exec", elfHeader(1, 0, 2, 0x03), "/bin/x86_exec"},
		{"x86_pie_gnu_abi", elfHeader(1, 3, 3, 0x03), "/bin/x86_pie"},
	}
	for _, tc := range positive {
		t.Run(tc.name, func(t *testing.T) {
			match, err := registry.Match(nil, tc.header, tc.binPath, []string{"prog", "--flag"}, nil)
			if err != nil {
				t.Fatalf("Match returned error: %v", err)
			}
			if match == nil {
				t.Fatalf("Match returned nil for %s", tc.name)
			}
			if match.Interpreter != xta64.LoaderPath {
				t.Fatalf("Interpreter = %q, want %q", match.Interpreter, xta64.LoaderPath)
			}
			wantArgv := []string{xta64.LoaderPath, tc.binPath, "--flag"}
			if !slices.Equal(match.Argv, wantArgv) {
				t.Fatalf("Argv = %#v, want %#v", match.Argv, wantArgv)
			}
			if !slices.Equal(match.EnvAdd, wantEnv) {
				t.Fatalf("EnvAdd = %#v, want %#v", match.EnvAdd, wantEnv)
			}
		})
	}

	negative := []struct {
		name   string
		header []byte
	}{
		{"arm64_exec", elfHeader(2, 0, 2, 0xb7)},
		{"x64_rel", elfHeader(2, 0, 1, 0x3e)},
		{"x86_rel", elfHeader(1, 0, 1, 0x03)},
		{"elf64_em_386", elfHeader(2, 0, 2, 0x03)},
		{"elf32_em_x86_64", elfHeader(1, 0, 2, 0x3e)},
		{"non_elf", []byte("#!/bin/sh\necho hi\n")},
	}
	for _, tc := range negative {
		t.Run(tc.name, func(t *testing.T) {
			match, err := registry.Match(nil, tc.header, "/bin/other", []string{"other"}, nil)
			if err != nil {
				t.Fatalf("Match returned error: %v", err)
			}
			if match != nil {
				t.Fatalf("unexpected match for %s: %+v", tc.name, match)
			}
		})
	}
}
