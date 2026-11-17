package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"
)

// guestPrograms are the raw x64 start-up checks assembled from xta64/tests/guest.
var guestPrograms = map[string]string{
	"guest":       "write_exit.s",
	"bss":         "bss_exit.s",
	"brk":         "brk_exit.s",
	"clone-stack": "clone_stack.s",
	"signal-ymm":  "signal_ymm.s",
	"smc":         "smc.s",
}

// runX64Inputs assembles a rootfs with the xta64 loader at /loader, Box64's dynamic test01
// at /dynamic and the raw guest programs; with -manifest it adds the official Box64 tests.
// The A64 glibc closure comes from the runtime mount at /sys/kernel/xta64 as in the product.
func runX64Inputs(t *tool, arguments []string) error {
	set := t.flags("-output DIR [-manifest FILE]")
	output := set.String("output", "tests/build/xta64", "directory that receives rootfs/")
	manifest := set.String("manifest", "", "Box64 CTest manifest; also copies its test programs and x64lib")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	rootfs := filepath.Join(t.path(*output), "rootfs")
	if err := os.RemoveAll(rootfs); err != nil {
		return err
	}
	if err := run(t.command("", "cargo", "run", "--quiet", "--locked",
		"--manifest-path", "xta64/tools/xta64-build/Cargo.toml", "--", "loader", rootfs)); err != nil {
		return err
	}
	box64 := filepath.Join(t.root, "third_party/box64")
	if err := link(filepath.Join(box64, "tests/test01"), filepath.Join(rootfs, "dynamic")); err != nil {
		return err
	}
	for name, source := range guestPrograms {
		if err := run(t.command("", "zig", "cc", "-target", "x86_64-linux-musl", "-static", "-nostdlib",
			"-no-pie", "-Wl,-e,_start", "-Wl,--build-id=none",
			filepath.Join("xta64/tests/guest", source), "-o", filepath.Join(rootfs, name))); err != nil {
			return err
		}
	}
	if *manifest != "" {
		tests, err := readManifest(t.path(*manifest))
		if err != nil {
			return err
		}
		for _, test := range tests {
			program := test.definitions()["TEST_ARGS"]
			relative, err := filepath.Rel(box64, program)
			if err != nil || strings.HasPrefix(relative, "..") {
				return fmt.Errorf("%s: %s is outside third_party/box64", test.Name, program)
			}
			if err := link(program, filepath.Join(rootfs, "box64", relative)); err != nil {
				return err
			}
		}
		// Box64 keeps these libraries emulated on purpose; they are not the x64 glibc path.
		libraries, err := filepath.Glob(filepath.Join(box64, "x64lib/*"))
		if err != nil {
			return err
		}
		for _, library := range libraries {
			if info, err := os.Stat(library); err == nil && info.Mode().IsRegular() {
				if err := link(library, filepath.Join(rootfs, "box64/x64lib", filepath.Base(library))); err != nil {
					return err
				}
			}
		}
	}
	fmt.Println(rootfs)
	return nil
}

// box64Test is one entry of the frozen Box64 CTest manifest.
type box64Test struct {
	Name       string   `json:"name"`
	Command    []string `json:"command"`
	Properties []struct {
		Name  string          `json:"name"`
		Value json.RawMessage `json:"value"` // a string or a list, depending on the property
	} `json:"properties"`
}

func (b box64Test) definitions() map[string]string {
	result := map[string]string{}
	for _, item := range b.Command {
		if name, value, ok := strings.Cut(item, "="); ok && strings.HasPrefix(name, "TEST_") {
			result[name] = value
		}
	}
	return result
}

func (b box64Test) environment() []string {
	var result []string
	for _, property := range b.Properties {
		var values []string
		if property.Name == "ENVIRONMENT" && json.Unmarshal(property.Value, &values) == nil {
			result = append(result, values...)
		}
	}
	return result
}

func readManifest(path string) ([]box64Test, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var manifest struct {
		Tests []box64Test `json:"tests"`
	}
	if err := json.Unmarshal(data, &manifest); err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	return manifest.Tests, nil
}

type suiteResult struct {
	Name           string   `json:"name"`
	Exit           int      `json:"exit"`
	ReferenceMatch bool     `json:"reference_match"`
	Seconds        float64  `json:"seconds"`
	Environment    []string `json:"environment"`
}

// runBox64Suite runs every manifest test serially with the upstream environment and compares
// the guest stdout byte for byte with the reference output.
func runBox64Suite(t *tool, arguments []string) error {
	set := t.flags("-manifest FILE -rootfs DIR")
	manifest := set.String("manifest", "", "Box64 CTest manifest")
	rootfs := set.String("rootfs", "", "rootfs from x64-inputs -manifest")
	timeout := set.Duration("timeout", 2*time.Minute, "per-test driver deadline")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	tests, err := readManifest(t.path(*manifest))
	if err != nil {
		return err
	}
	h, err := t.prepareHosted(t.path(*rootfs), "", false)
	if err != nil {
		return err
	}
	defer h.d.close()
	box64 := filepath.Join(t.root, "third_party/box64")
	var results []suiteResult
	passed := 0
	for _, test := range tests {
		definitions := test.definitions()
		relative, err := filepath.Rel(box64, definitions["TEST_ARGS"])
		if err != nil {
			return err
		}
		argv := []string{"/loader", "/box64/" + filepath.ToSlash(relative)}
		if extra := definitions["TEST_ARGS2"]; extra != "" {
			argv = append(argv, extra)
		}
		environment := []string{"BOX64_NOBANNER=1", "BOX64_LOG=0", "BOX64_LD_LIBRARY_PATH=/box64/x64lib"}
		for _, item := range test.environment() {
			// The manifest's library path is a host directory; the guest uses /box64/x64lib.
			if !strings.HasPrefix(item, "BOX64_LD_LIBRARY_PATH=") {
				environment = append(environment, item)
			}
		}
		report := filepath.Join(t.report, test.Name)
		started := time.Now()
		code, err := h.run(report, hostedRun{data: "data-" + test.Name, environment: environment,
			timeout: *timeout, argv: argv})
		if err != nil {
			return err
		}
		reference, err := os.ReadFile(definitions["TEST_REFERENCE"])
		if err != nil {
			return err
		}
		stdout, err := os.ReadFile(filepath.Join(report, "guest.stdout"))
		match := err == nil && bytes.Equal(stdout, reference)
		if code == 0 && match {
			passed++
		}
		results = append(results, suiteResult{test.Name, code, match, time.Since(started).Seconds(), test.environment()})
		fmt.Printf("%s: exit=%d reference=%v\n", test.Name, code, match)
	}
	summary, err := json.MarshalIndent(map[string]any{"passed": passed, "total": len(results), "tests": results}, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(t.report, "summary.json"), append(summary, '\n'), 0o644); err != nil {
		return err
	}
	fmt.Printf("Box64 hosted: %d/%d passed\n", passed, len(results))
	if passed != len(results) {
		return exitCode(1)
	}
	return nil
}
