package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
)

var (
	dispatchModes = []string{"native", "hash", "dense", "dense_proven", "sparse", "sparse_proven",
		"compact", "gateway", "gateway_bti", "affine", "pic1", "pic4"}
	// targets, stride, order, body
	dispatchCases = []struct {
		count, stride int
		order         string
		body          int
	}{{1, 16, "cycle", 16}, {4, 16, "cycle", 16}, {4, 16, "random", 16}, {64, 16, "random", 16},
		{512, 16, "random", 16}, {1024, 16, "random", 16}, {8192, 16, "random", 16}, {64, 4096, "random", 16},
		{256, 4096, "random", 16}, {8192, 4096, "random", 16}, {512, 64, "random", 256},
		{4096, 256, "random", 256}, {4, 16, "skew90", 16}, {64, 16, "skew90", 16}}
)

type a64dispatch struct {
	t             *tool
	d             *device
	cpu, smallCPU int
	iterations    int
	full          bool
}

// runA64Dispatch builds the standalone control-flow candidates with the NDK clang and measures
// them on the device. It installs nothing and says nothing about the APK's speed.
func runA64Dispatch(t *tool, arguments []string) error {
	set := t.flags("[-cpu 7] [-small-cpu 0] [-iterations N] [-full] [-pmu] [-suite all|lookup|returns|space]")
	x := &a64dispatch{t: t}
	set.IntVar(&x.cpu, "cpu", 7, "big CPU; two-thread runs also use the CPU before it")
	set.IntVar(&x.smallCPU, "small-cpu", 0, "small CPU for -full")
	set.IntVar(&x.iterations, "iterations", 1000000, "lookups per pass, 1..100000000")
	set.BoolVar(&x.full, "full", false, "add the small CPU and two-thread measurements")
	pmu := set.Bool("pmu", false, "count hardware events with the device simpleperf")
	suite := set.String("suite", "all", "all, lookup, returns or space")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if x.iterations < 1 || x.iterations > 100000000 || x.cpu < 1 || x.smallCPU < 0 ||
		!slices.Contains([]string{"all", "lookup", "returns", "space"}, *suite) {
		return fmt.Errorf("invalid CPU, iteration count or -suite")
	}
	var err error
	if x.d, err = t.open(); err != nil {
		return err
	}
	defer x.d.close()
	if err := x.build(); err != nil {
		return err
	}
	for _, step := range []struct {
		name    string
		measure func() error
	}{{"lookup", x.lookup}, {"returns", x.returns}, {"space", x.space}} {
		if *suite == "all" || *suite == step.name {
			if err := step.measure(); err != nil {
				return err
			}
		}
	}
	if *pmu {
		return x.pmu()
	}
	return nil
}

func (x *a64dispatch) build() error {
	clang := filepath.Join(os.Getenv("ANDROID_NDK_BIN"), "aarch64-linux-android26-clang")
	source := filepath.Join(x.t.root, "tests/bench/a64dispatch")
	elfs := map[string]string{}
	for name, files := range map[string][]string{"lookup": {"lookup.c", "lookup.S"}, "returns": {"returns.c", "returns.S"}, "space": {"space.c"}} {
		output := filepath.Join(x.t.report, name)
		arguments := []string{"-O3", "-g0", "-Wall", "-Wextra", "-Werror", "-fPIE", "-pie"}
		for _, file := range files {
			arguments = append(arguments, filepath.Join(source, file))
		}
		compile := exec.Command(clang, append(arguments, "-o", output)...)
		compile.Stderr = os.Stderr
		if err := run(compile); err != nil {
			return err
		}
		if err := x.d.push(output, name); err != nil {
			return err
		}
		elfs[name], _ = fileDigest(output)
	}
	version, _ := exec.Command(clang, "--version").Output()
	sources := map[string]string{}
	entries, _ := os.ReadDir(source)
	for _, entry := range entries {
		if extension := filepath.Ext(entry.Name()); extension == ".c" || extension == ".S" {
			sources[entry.Name()], _ = fileDigest(filepath.Join(source, entry.Name()))
		}
	}
	shell := func(argv ...string) string {
		out, _ := x.d.output("shell", quote(argv))
		return strings.TrimSpace(out)
	}
	return writeJSON(filepath.Join(x.t.report, "identity.json"), map[string]any{
		"device": x.t.serial, "model": shell("getprop", "ro.product.model"),
		"sdk": shell("getprop", "ro.build.version.sdk"), "page_bytes": shell("getconf", "PAGESIZE"),
		"build": "standalone NDK clang -O3 -g0; no APK", "compiler": string(version), "ELFs": elfs,
		"arguments": map[string]any{"cpu": x.cpu, "small_cpu": x.smallCPU, "iterations": x.iterations, "full": x.full},
		"sources":   sources})
}

func (x *a64dispatch) device(argv ...string) (string, error) {
	return x.d.output("shell", quote(argv))
}

func (x *a64dispatch) lookup() error {
	type group struct {
		cpu, threads int
		cases        []int
	}
	all := make([]int, len(dispatchCases))
	for i := range all {
		all[i] = i
	}
	groups := []group{{x.cpu, 1, all}}
	if x.full {
		groups = append(groups, group{x.smallCPU, 1, []int{0, 2, 5, 6, 8, 11, 12, 13}}, group{x.cpu, 2, []int{2, 5, 8, 11}})
	}
	output, err := os.Create(filepath.Join(x.t.report, "lookup.jsonl"))
	if err != nil {
		return err
	}
	defer output.Close()
	for _, g := range groups {
		for turn := range 2 {
			for _, index := range g.cases {
				c := dispatchCases[index]
				modes := slices.Clone(dispatchModes)
				if turn == 1 {
					slices.Reverse(modes)
				}
				for _, mode := range modes {
					out, err := x.device(x.d.path("lookup"), mode, strconv.Itoa(c.count), strconv.Itoa(c.stride), c.order,
						strconv.Itoa(x.iterations), strconv.Itoa(g.threads), strconv.Itoa(g.cpu), strconv.Itoa(c.body), "4")
					if err != nil {
						return err
					}
					for _, line := range strings.Split(strings.TrimSpace(out), "\n") {
						var row map[string]any
						if err := json.Unmarshal([]byte(line), &row); err != nil {
							return fmt.Errorf("lookup %s: %w: %s", mode, err, line)
						}
						row["turn"] = turn
						encoded, _ := json.Marshal(row)
						fmt.Fprintln(output, string(encoded))
					}
				}
				fmt.Printf("lookup CPU %d, threads %d, targets %d, stride %d, %s\n", g.cpu, g.threads, c.count, c.stride, c.order)
			}
		}
	}
	return nil
}

func (x *a64dispatch) returns() error {
	cpus := []int{x.cpu}
	if x.full {
		cpus = append(cpus, x.smallCPU)
	}
	var text strings.Builder
	for _, cpu := range cpus {
		out, err := x.device(x.d.path("returns"), strconv.Itoa(cpu))
		if err != nil {
			return err
		}
		text.WriteString(out)
	}
	return os.WriteFile(filepath.Join(x.t.report, "returns.jsonl"), []byte(text.String()), 0o644)
}

func (x *a64dispatch) space() error {
	out, err := x.device(x.d.path("space"))
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(x.t.report, "space.jsonl"), []byte(out), 0o644)
}

// pmu counts one hardware event per run: this phone multiplexes even three events.
func (x *a64dispatch) pmu() error {
	directory := filepath.Join(x.t.report, "pmu")
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return err
	}
	for _, c := range []struct {
		count, stride int
		order         string
	}{{1, 16, "cycle"}, {4, 16, "random"}, {256, 4096, "random"}, {8192, 4096, "random"}} {
		for _, mode := range []string{"native", "hash", "dense", "compact", "gateway", "pic4"} {
			for _, event := range []string{"cpu-cycles", "instructions", "branch-misses"} {
				command := x.d.adb("shell", quote([]string{"simpleperf", "stat", "-e", event, "--", x.d.path("lookup"), mode,
					strconv.Itoa(c.count), strconv.Itoa(c.stride), c.order, "10000000", "1", strconv.Itoa(x.cpu), "16", "2"}))
				out, err := command.CombinedOutput()
				path := filepath.Join(directory, fmt.Sprintf("%d-%d-%s-%s-%s.log", c.count, c.stride, c.order, mode, event))
				if writeErr := os.WriteFile(path, out, 0o644); writeErr != nil {
					return writeErr
				}
				if err != nil {
					return fmt.Errorf("PMU unavailable; see %s", path)
				}
			}
		}
	}
	return nil
}
