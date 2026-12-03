package main

import (
	"fmt"
	"os"
	"path/filepath"
)

// runUpstreamProbes builds the libc-free guest instruction probes with Bazel into -output; no device.
func runUpstreamProbes(t *tool, arguments []string) error {
	set := t.flags("[-output DIR]")
	output := set.String("output", "tests/build/probes/arm64/bin", "directory that receives NAME_test")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	binaries, err := t.bazelBuild("", "//tests/upstream:probes")
	if err != nil {
		return err
	}
	directory := t.path(*output)
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return err
	}
	for _, src := range binaries {
		if err := copyFile(src, filepath.Join(directory, filepath.Base(src)), 0o755); err != nil {
			return err
		}
	}
	fmt.Println("guest instruction probes:", directory)
	return nil
}
