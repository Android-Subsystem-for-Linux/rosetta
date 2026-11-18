package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
)

var (
	ntsyncTargets = []string{"linux_ntsync_test", "ntsync_contract_test", "ntsync_bench_test"}
	tapRecord     = regexp.MustCompile(`(?m)^(not )?ok \d+ (.+)$`)
	kselftestCase = regexp.MustCompile(`(?m)^TEST\(([^)]+)\)`)
)

type ntsyncSource struct {
	Commit string            `json:"commit"`
	Files  map[string]string `json:"files"`
}

// runNtsyncBuild fetches the pinned Linux selftest sources and builds them, with the contract
// and benchmark programs, into static arm64 Linux ELFs in the upstream build image.
func runNtsyncBuild(t *tool, arguments []string) error {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	image := set.String("image", "rosetta-upstream-baseline:arm64", "build image; upstream-build creates it")
	if err := set.Parse(arguments); err != nil {
		return err
	}
	inputs := filepath.Join(t.root, "tests/ntsync")
	output := filepath.Join(t.root, "tests/build/ntsync")
	linux := filepath.Join(output, "linux")
	manifest, err := os.ReadFile(filepath.Join(inputs, "linux-source.json"))
	if err != nil {
		return err
	}
	var source ntsyncSource
	if err := json.Unmarshal(manifest, &source); err != nil {
		return err
	}
	for name, digest := range source.Files {
		path := filepath.Join(linux, name)
		if sum, _ := fileDigest(path); sum == digest {
			continue
		}
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			return err
		}
		if err := download("https://raw.githubusercontent.com/torvalds/linux/"+source.Commit+"/"+name, path); err != nil {
			return err
		}
		if sum, _ := fileDigest(path); sum != digest {
			return fmt.Errorf("%s: SHA-256 %s differs from the pinned %s", name, sum, digest)
		}
	}
	for _, directory := range []string{"bin", "original"} {
		if err := os.MkdirAll(filepath.Join(output, directory), 0o755); err != nil {
			return err
		}
	}
	if err := os.WriteFile(filepath.Join(output, "linux-source.json"), manifest, 0o644); err != nil {
		return err
	}
	script := strings.Join([]string{
		"make -B -C /linux/tools/testing/selftests/drivers/ntsync V=1 OUTPUT=/out/original " +
			"KHDR_INCLUDES=-I/linux/include/uapi USERLDFLAGS=-static",
		"cp /out/original/ntsync /out/bin/linux_ntsync_test",
		"gcc -O2 -g -Wall -Wextra -Werror -static -pthread -I/linux/include/uapi " +
			"-I/linux/tools/testing/selftests /inputs/contract.c -o /out/bin/ntsync_contract_test",
		"gcc -O2 -g -Wall -Wextra -Werror -static -pthread -I/linux/include/uapi " +
			"/inputs/bench.c -o /out/bin/ntsync_bench_test",
	}, "\n")
	build := exec.Command("docker", "run", "--rm", "--platform", "linux/arm64", "-v", linux+":/linux:ro",
		"-v", inputs+":/inputs:ro", "-v", output+":/out", *image, "bash", "-euc", script)
	build.Stderr = os.Stderr
	if err := run(build); err != nil {
		return err
	}
	digests := map[string]string{}
	for _, target := range ntsyncTargets {
		if digests[target], err = fileDigest(filepath.Join(output, "bin", target)); err != nil {
			return err
		}
	}
	fmt.Println(filepath.Join(output, "bin"))
	return writeJSON(filepath.Join(output, "elf-sha256.json"), digests)
}

type tapReport struct {
	Expected  []string `json:"expected"`
	Completed []string `json:"completed"`
	Failed    []string `json:"failed"`
	Missing   []string `json:"missing"`
	Extra     []string `json:"extra"`
	Skipped   []string `json:"skipped"`
}

// runNtsync runs the three programs as standalone probes through the upstream runner and
// checks that the TAP output covers every test of their sources.
func runNtsync(t *tool, arguments []string) error {
	set := t.flags("")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	build := filepath.Join(t.root, "tests/build/ntsync")
	probe := append([]string{"-probe", "-bin", filepath.Join(build, "bin"), "-jobs", "1",
		"-serial", t.serial, "-report", t.report}, ntsyncTargets...)
	runErr := runUpstream(t, probe)
	if _, ok := runErr.(exitCode); runErr != nil && !ok {
		return runErr
	}
	failed := runErr != nil
	reports := map[string]tapReport{}
	sources := map[string]string{
		"linux_ntsync_test":    filepath.Join(build, "linux/tools/testing/selftests/drivers/ntsync/ntsync.c"),
		"ntsync_contract_test": filepath.Join(t.root, "tests/ntsync/contract.c"),
	}
	for target, source := range sources {
		text, err := os.ReadFile(source)
		if err != nil {
			return err
		}
		var expected []string
		for _, match := range kselftestCase.FindAllStringSubmatch(string(text), -1) {
			expected = append(expected, "global."+match[1])
		}
		log, err := os.ReadFile(filepath.Join(t.report, "logs", target, "shard-0-case-0/output.log"))
		if err != nil {
			return err
		}
		report := tapReport{Expected: expected, Completed: []string{}, Failed: []string{}, Skipped: []string{}}
		for _, record := range tapRecord.FindAllStringSubmatch(string(log), -1) {
			name, annotation, _ := strings.Cut(record[2], " # ")
			name = strings.TrimSpace(name)
			report.Completed = append(report.Completed, name)
			if record[1] != "" {
				report.Failed = append(report.Failed, name)
			}
			if strings.Contains(strings.ToUpper(annotation), "SKIP") {
				report.Skipped = append(report.Skipped, name)
			}
		}
		var duplicates []string
		report.Missing, report.Extra, duplicates = coverage(expected, report.Completed)
		failed = failed || len(report.Failed)+len(report.Missing)+len(report.Extra)+len(duplicates) > 0
		reports[target] = report
	}
	bench, err := os.ReadFile(filepath.Join(t.report, "logs/ntsync_bench_test/shard-0-case-0/output.log"))
	if err != nil {
		return err
	}
	var benchmarks []any
	for _, line := range strings.Split(string(bench), "\n") {
		var record any
		if strings.HasPrefix(line, "{") && json.Unmarshal([]byte(line), &record) == nil {
			benchmarks = append(benchmarks, record)
		}
	}
	failed = failed || len(benchmarks) != 1
	var source any
	manifest, err := os.ReadFile(filepath.Join(build, "linux-source.json"))
	if err == nil {
		err = json.Unmarshal(manifest, &source)
	}
	if err != nil {
		return err
	}
	result := map[string]any{"tests": reports, "benchmark": benchmarks, "failed": failed, "linux_source": source}
	if err := writeJSON(filepath.Join(t.report, "ntsync-results.json"), result); err != nil {
		return err
	}
	encoded, _ := json.MarshalIndent(result, "", "  ")
	fmt.Println(string(encoded))
	if failed {
		return exitCode(1)
	}
	return nil
}
