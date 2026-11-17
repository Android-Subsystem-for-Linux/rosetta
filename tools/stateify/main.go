// Command stateify generates gVisor save/restore code for out-of-tree Sentry packages.
//
// The go branch of gVisor ships pre-generated *_state_autogen.go files without
// the generator. This module pins tools/go_stateify to the fork's base release
// and reproduces the grouping of gVisor's go_library rule: source files are
// split by the same special suffixes, and every group that declares
// "+stateify savable" types gets one <pkg><suffix>_state_autogen.go.
//
// Package directories are relative to the repository root:
//
//	go run -C tools/stateify . core/pkg/sentry/boot ...
package main

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"

	"golang.org/x/tools/imports"
)

const (
	annotation   = "+stateify savable"
	statePackage = "gvisor.dev/gvisor/pkg/state"
)

// Suffixes from tools/bazeldefs/tags.bzl at the fork's base release.
var suffixes = explode(explode(
	[]string{"_386", "_aarch64", "_amd64", "_arm", "_arm64", "_arm64_4k", "_arm64_64k", "_mips",
		"_mips64", "_mips64le", "_mipsle", "_ppc64", "_ppc64le", "_riscv64", "_s390x",
		"_sparc64", "_x86", "_32bit", "_64bit"},
	[]string{"_linux", "_nonlinux"}),
	[]string{"_impl", "_race", "_norace", "_unsafe", "_opts", "_testonly", "_custom"})

func explode(tags, suffixes []string) []string {
	result := append(append([]string{}, tags...), suffixes...)
	for _, t := range tags {
		for _, s := range suffixes {
			result = append(result, t+s, s+t)
		}
	}
	return result
}

// suffixOf follows calculate_sets in tools/defs.bzl: the last matching suffix wins.
func suffixOf(name string) string {
	target := ""
	for _, suffix := range suffixes {
		if strings.HasSuffix(name, suffix+".go") {
			target = suffix
		}
	}
	return target
}

func main() {
	if len(os.Args) < 2 {
		fail(fmt.Errorf("usage: stateify PACKAGE_DIR..."))
	}
	stateify, err := toolBinary("go_stateify")
	if err != nil {
		fail(err)
	}
	// The working directory is this module, two levels below the repository root.
	root, err := filepath.Abs("../..")
	if err != nil {
		fail(err)
	}
	for _, relative := range os.Args[1:] {
		if err := generate(stateify, root, relative); err != nil {
			fail(fmt.Errorf("%s: %w", relative, err))
		}
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "stateify:", err)
	os.Exit(1)
}

// toolBinary builds a tool pinned by this module; go_stateify must run in the
// package directory, which `go tool` from this module would not allow.
func toolBinary(name string) (string, error) {
	out, err := run(exec.Command("go", "tool", "-n", name))
	return strings.TrimSpace(string(out)), err
}

func run(command *exec.Cmd) ([]byte, error) {
	var stderr bytes.Buffer
	command.Stderr = &stderr
	out, err := command.Output()
	if err != nil {
		return nil, fmt.Errorf("%s: %w\n%s", strings.Join(command.Args, " "), err, stderr.Bytes())
	}
	return out, nil
}

func generate(stateify, root, relative string) error {
	dir := filepath.Join(root, relative)
	groups, err := groups(dir)
	if err != nil {
		return err
	}
	stale, err := filepath.Glob(filepath.Join(dir, "*_state_autogen.go"))
	if err != nil {
		return err
	}
	for _, path := range stale {
		if err := os.Remove(path); err != nil {
			return err
		}
	}
	for _, suffix := range sortedKeys(groups) {
		output := filepath.Join(dir, filepath.Base(dir)+suffix+"_state_autogen.go")
		command := exec.Command(stateify, "-fullpkg="+filepath.ToSlash(relative), "-statepkg="+statePackage, "-output="+output, "--")
		command.Args = append(command.Args, groups[suffix]...)
		command.Dir = dir
		if _, err := run(command); err != nil {
			return err
		}
		source, err := os.ReadFile(output)
		if err != nil {
			return err
		}
		formatted, err := imports.Process(output, source, nil)
		if err != nil {
			return err
		}
		if err := os.WriteFile(output, formatted, 0o644); err != nil {
			return err
		}
	}
	return nil
}

// groups splits the product sources by suffix and keeps groups with savable types.
// go_stateify ANDs the build constraints of all inputs; files such as *_other.go
// carry a constraint without a suffix, so inputs are limited to the product target.
func groups(dir string) (map[string][]string, error) {
	command := exec.Command("go", "list", "-e", "-f", `{{join .GoFiles "\n"}}{{"\n"}}{{join .CgoFiles "\n"}}`, ".")
	command.Dir = dir
	command.Env = append(os.Environ(), "GOOS=android", "GOARCH=arm64", "CGO_ENABLED=1", "GOFLAGS=")
	out, err := run(command)
	if err != nil {
		return nil, err
	}
	result := map[string][]string{}
	savable := map[string]bool{}
	names := strings.Fields(string(out))
	sort.Strings(names)
	for _, name := range names {
		if strings.Contains(name, "_autogen") {
			continue
		}
		source, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil {
			return nil, err
		}
		suffix := suffixOf(name)
		result[suffix] = append(result[suffix], name)
		savable[suffix] = savable[suffix] || bytes.Contains(source, []byte(annotation))
	}
	for suffix := range result {
		if !savable[suffix] {
			delete(result, suffix)
		}
	}
	return result, nil
}

func sortedKeys(groups map[string][]string) []string {
	keys := make([]string, 0, len(groups))
	for key := range groups {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	return keys
}
