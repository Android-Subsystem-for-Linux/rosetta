package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

var (
	ntsyncTargets = []string{"linux_ntsync_test", "ntsync_contract_test", "ntsync_bench_test"}
	tapRecord     = regexp.MustCompile(`(?m)^(not )?ok \d+ (.+)$`)
	kselftestCase = regexp.MustCompile(`(?m)^TEST\(([^)]+)\)`)
)

type tapReport struct {
	Expected  []string `json:"expected"`
	Completed []string `json:"completed"`
	Failed    []string `json:"failed"`
	Missing   []string `json:"missing"`
	Extra     []string `json:"extra"`
	Skipped   []string `json:"skipped"`
}

// runNtsync builds the static Linux ARM64 musl ntsync ELFs via Bazel, runs them as standalone
// probes through the upstream runner, and verifies TAP coverage against their original sources.
func runNtsync(t *tool, arguments []string) error {
	set := t.flags("")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	outputs, _, err := t.bazelBuildOutputs("", "//tests/ntsync:all_bins", "//tests/ntsync:ntsync_sources")
	if err != nil {
		return err
	}
	bins, err := targetOutputs(outputs, "//tests/ntsync:all_bins")
	if err != nil {
		return err
	}
	binFiles := make(map[string]string, len(bins))
	for _, p := range bins {
		binFiles[filepath.Base(p)] = p
	}
	for _, target := range ntsyncTargets {
		if binFiles[target] == "" {
			return fmt.Errorf("missing %s in //tests/ntsync:all_bins", target)
		}
	}
	srcFiles, err := targetOutputs(outputs, "//tests/ntsync:ntsync_sources")
	if err != nil {
		return err
	}
	byBase := make(map[string]string, len(srcFiles))
	for _, p := range srcFiles {
		byBase[filepath.Base(p)] = p
	}
	probe := append([]string{"-probe", "-jobs", "1", "-serial", t.serial, "-report", t.report}, ntsyncTargets...)
	runErr := runUpstreamWithBins(t, probe, binFiles)
	var code exitCode
	if runErr != nil && !errors.As(runErr, &code) {
		return runErr
	}
	failed := runErr != nil
	reports := map[string]tapReport{}
	sources := map[string]string{
		"linux_ntsync_test":    byBase["ntsync.c"],
		"ntsync_contract_test": byBase["contract.c"],
	}
	for target, source := range sources {
		report, ok, err := parseTAPReport(source, filepath.Join(t.report, "logs", target, "shard-0-case-0/output.log"))
		if err != nil {
			return err
		}
		failed = failed || !ok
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
	if err := readJSON(byBase["manifest.json"], &source); err != nil {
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

func parseTAPReport(source, logPath string) (tapReport, bool, error) {
	text, err := os.ReadFile(source)
	if err != nil {
		return tapReport{}, false, err
	}
	var expected []string
	for _, match := range kselftestCase.FindAllStringSubmatch(string(text), -1) {
		expected = append(expected, "global."+match[1])
	}
	log, err := os.ReadFile(logPath)
	if err != nil {
		return tapReport{}, false, err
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
	ok := len(report.Failed)+len(report.Missing)+len(report.Extra)+len(duplicates) == 0
	return report, ok, nil
}
