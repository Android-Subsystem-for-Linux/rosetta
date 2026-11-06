//go:build (linux || android) && arm64

// Package xta64 provides assets-backed runtime resources to guest tmpfs.
package xta64

import (
	"fmt"
	"io"
	"sort"
	"strings"

	"github.com/LukeXeon/rosetta/core/assets"
)

const (
	BasePath       = "/sys/kernel/xta64"
	LoaderPath     = BasePath + "/loader"
	LibrariesPath  = BasePath + "/lib"
	Box64CachePath = "/var/cache/x64loader"
	LicensesPath   = BasePath + "/licenses"
)

// Loader parses its own resource manifest; the underlying backend stays opaque.
type Loader struct{ resources assets.Resources }

func New(resources assets.Resources) *Loader { return &Loader{resources: resources} }

func (l *Loader) Open(name string) (io.ReadSeekCloser, error) {
	return l.resources.Open("xta64/" + name)
}

func (l *Loader) ReadDir(dir string) ([]string, error) {
	sums, err := l.resources.ReadFile("xta64/SHA256SUMS")
	if err != nil {
		return nil, fmt.Errorf("xta64: manifest: %w", err)
	}
	prefix := dir + "/"
	var names []string
	for _, line := range strings.Split(string(sums), "\n") {
		fields := strings.Fields(line)
		if len(fields) != 2 || !strings.HasPrefix(fields[1], prefix) {
			continue
		}
		name := strings.TrimPrefix(fields[1], prefix)
		if name != "" && !strings.Contains(name, "/") {
			names = append(names, name)
		}
	}
	sort.Strings(names)
	return names, nil
}
