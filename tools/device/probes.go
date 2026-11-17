package main

import (
	"fmt"
	"os"
	"path/filepath"
)

// upstreamProbes are the libc-free guest instruction probes of tests/upstream, run by its
// runner in probe mode.
var upstreamProbes = []string{
	"exclusive_linear", "exclusive_branch", "x18_guest", "x18_memory_guest", "ld2_post_guest",
	"cache_maintenance_guest", "literal_guest", "jit_coherence_guest",
}

// runUpstreamProbes assembles the probes with the NDK compiler into -output; no device.
func runUpstreamProbes(t *tool, arguments []string) error {
	set := t.flags("[-output DIR]")
	output := set.String("output", "tests/build/probes/arm64/bin", "directory that receives NAME_test")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	compiler := os.Getenv(androidCompiler)
	if compiler == "" {
		return fmt.Errorf("%s is not set; run through ./gradlew device", androidCompiler)
	}
	directory := t.path(*output)
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return err
	}
	for _, name := range upstreamProbes {
		if err := run(t.command("", compiler, "-nostdlib", "-static", "-Wl,-e,_start", "-Wl,--no-dynamic-linker",
			"-o", filepath.Join(directory, name+"_test"), filepath.Join("tests/upstream", name+".S"))); err != nil {
			return err
		}
	}
	fmt.Println("guest instruction probes:", directory)
	return nil
}
