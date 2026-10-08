//go:build (linux || android) && arm64

// Package systemruntime provides assets-backed runtime resources to guest tmpfs.
package systemruntime

import (
	"fmt"
	"io"
	"sort"
	"strings"

	"github.com/LukeXeon/rosetta/core/assets"
)

const (
	BasePath      = "/sys/kernel/x64loader"
	Box64Path     = BasePath + "/box64"
	LibrariesPath = BasePath + "/lib"
	CachePath     = "/var/cache/x64loader"
	LicensesPath  = BasePath + "/licenses"
)

// Loader parses its own resource manifest; the underlying backend stays opaque.
type Loader struct{ resources assets.Resources }

func New(resources assets.Resources) *Loader { return &Loader{resources: resources} }

func (l *Loader) Open(name string) (io.ReadSeekCloser, error) {
	return l.resources.Open("x64loader/" + name)
}

func (l *Loader) ReadDir(dir string) ([]string, error) {
	sums, err := l.resources.ReadFile("x64loader/SHA256SUMS")
	if err != nil {
		return nil, fmt.Errorf("systemruntime: manifest: %w", err)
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
