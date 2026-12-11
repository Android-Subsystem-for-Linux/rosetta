// Package goexport loads rules_go .x export archives and stdlib .a archives
// into a go/types Importer for Bazel-hosted Go code generators.
package goexport

import (
	"fmt"
	"go/importer"
	"go/token"
	"go/types"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
)

// StringList implements flag.Value for repeatable string flags.
type StringList []string

func (s *StringList) String() string { return strings.Join(*s, ",") }

func (s *StringList) Set(v string) error {
	*s = append(*s, v)
	return nil
}

// ParseExports parses repeatable "importpath=path.x" flag entries.
func ParseExports(entries []string) (map[string]string, error) {
	exports := make(map[string]string, len(entries))
	for _, entry := range entries {
		impPath, filePath, ok := strings.Cut(entry, "=")
		if !ok || impPath == "" || filePath == "" {
			return nil, fmt.Errorf("invalid -export %q (expected importpath=file)", entry)
		}
		exports[impPath] = filePath
	}
	return exports, nil
}

// IndexStdlib scans a rules_go GoStdLib pkg directory and maps import paths to .a archives.
func IndexStdlib(pkgRoot string) (map[string]string, error) {
	entries, err := os.ReadDir(pkgRoot)
	if err != nil {
		return nil, fmt.Errorf("read stdlib pkg dir %s: %w", pkgRoot, err)
	}
	archives := map[string]string{}
	for _, entry := range entries {
		if !entry.IsDir() || entry.Name() == "include" || entry.Name() == "tool" {
			continue
		}
		targetRoot := filepath.Join(pkgRoot, entry.Name())
		err := filepath.WalkDir(targetRoot, func(p string, d fs.DirEntry, walkErr error) error {
			if walkErr != nil {
				return walkErr
			}
			if d.IsDir() || !strings.HasSuffix(p, ".a") {
				return nil
			}
			rel, err := filepath.Rel(targetRoot, p)
			if err != nil {
				return err
			}
			impPath := strings.TrimSuffix(filepath.ToSlash(rel), ".a")
			archives[impPath] = p
			return nil
		})
		if err != nil {
			return nil, err
		}
	}
	return archives, nil
}

// NewImporter builds a gc types.Importer backed by explicit export archives and stdlib archives.
func NewImporter(fset *token.FileSet, exportFlags []string, stdlibPkgDir string) (types.Importer, error) {
	exports, err := ParseExports(exportFlags)
	if err != nil {
		return nil, err
	}
	stdlibArchives, err := IndexStdlib(stdlibPkgDir)
	if err != nil {
		return nil, err
	}
	lookup := func(impPath string) (io.ReadCloser, error) {
		if f, ok := exports[impPath]; ok {
			return os.Open(f)
		}
		if f, ok := stdlibArchives[impPath]; ok {
			return os.Open(f)
		}
		return nil, fmt.Errorf("no export archive for %s", impPath)
	}
	return importer.ForCompiler(fset, "gc", lookup), nil
}
