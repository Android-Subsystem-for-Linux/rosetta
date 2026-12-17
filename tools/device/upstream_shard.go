package main

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strings"
	"syscall"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

var (
	gtestCompleted = regexp.MustCompile(`(?m)\[\s*(OK|FAILED|SKIPPED)\s*\] ([^ ,]+)(?:, where[^\n]*)? \(\d+ ms\)`)
	gtestStarted   = regexp.MustCompile(`\[ RUN\s*\] (\S+)`)
	gtestFailure   = regexp.MustCompile(`:\d+: Failure\b|\[\s*FAILED\s*\]`)
)

// runReport is one guest invocation: a discovery listing or the cases of one sandbox. The test
// APK writes the same record, with its own timing fields, for the targets it runs.
type runReport struct {
	Label string `json:"label"`
	RC    int    `json:"rc"`
	// The CLI writes null on success. The test APK omits the nullable field.
	Error         **string           `json:"error,omitempty"`
	Command       []string           `json:"command,omitempty"`
	ContainerID   string             `json:"container_id,omitempty"`
	Config        string             `json:"config,omitempty"`
	ConfigSHA256  string             `json:"config_sha256,omitempty"`
	Started       []string           `json:"started"`
	Completed     []string           `json:"completed"`
	Failed        []string           `json:"failed"`
	ExitCompleted []string           `json:"exit_completed"`
	Cases         []string           `json:"cases,omitzero"`
	Timings       map[string]float64 `json:"timings_seconds,omitzero"`
	ProcessRC     *int               `json:"process_rc,omitempty"`
	FixtureError  *string            `json:"fixture_error,omitempty"`
}

// CLI shard times are in monotonic seconds. Instrumentation reports nanoseconds.
type shardReport struct {
	Index          int         `json:"index"`
	RC             int         `json:"rc"`
	TimeoutSeconds int         `json:"timeout_seconds"`
	StartedNs      int64       `json:"started_monotonic_ns,omitempty"`
	DeadlineNs     int64       `json:"deadline_monotonic_ns,omitempty"`
	Started        float64     `json:"started_monotonic,omitempty"`
	Deadline       float64     `json:"deadline_monotonic,omitempty"`
	ElapsedSeconds float64     `json:"elapsed_seconds"`
	Expected       []string    `json:"expected"`
	Completed      []string    `json:"completed"`
	Failed         []string    `json:"failed"`
	Missing        []string    `json:"missing"`
	Unexpected     []string    `json:"unexpected"`
	Duplicates     []string    `json:"duplicates"`
	Runs           []runReport `json:"runs"`
	Errors         []string    `json:"errors"`
}

type targetReport struct {
	Target            string        `json:"target"`
	RC                int           `json:"rc"`
	Error             string        `json:"error,omitempty"`
	Policy            targetPolicy  `json:"policy"`
	Shards            []shardReport `json:"shards"`
	ElapsedSeconds    float64       `json:"elapsed_seconds"`
	Expected          []string      `json:"expected"`
	Completed         []string      `json:"completed"`
	Failed            []string      `json:"failed"`
	Missing           []string      `json:"missing"`
	Unexpected        []string      `json:"unexpected"`
	Duplicates        []string      `json:"duplicates"`
	Errors            []string      `json:"errors,omitzero"`
	Runs              []runReport   `json:"runs"`
	EmptyCompiled     *bool         `json:"empty_compiled_target,omitempty"`
	Jobs              int           `json:"jobs,omitempty"`
	PeakActiveKernels *int          `json:"peak_active_kernels,omitempty"`
}

// coverage fills the cases that are missing, unexpected or reported more than once.
func coverage(expected, completed []string) (missing, unexpected, duplicates []string) {
	want, seen := map[string]bool{}, map[string]int{}
	for _, name := range expected {
		want[name] = true
	}
	for _, name := range completed {
		seen[name]++
	}
	missing, unexpected, duplicates = []string{}, []string{}, []string{}
	for name := range want {
		if seen[name] == 0 {
			missing = append(missing, name)
		}
	}
	for name, count := range seen {
		if !want[name] {
			unexpected = append(unexpected, name)
		}
		if count > 1 {
			duplicates = append(duplicates, name)
		}
	}
	sort.Strings(missing)
	sort.Strings(unexpected)
	sort.Strings(duplicates)
	return
}

// parseCases reads --gtest_list_tests output in discovery order, disabled cases included.
func parseCases(text string) []string {
	cases, suite := []string{}, ""
	for _, raw := range strings.Split(text, "\n") {
		line, _, _ := strings.Cut(raw, "#")
		line = strings.TrimRight(line, " \t\r")
		switch {
		case line == "":
		case !strings.HasPrefix(line, " ") && strings.HasSuffix(line, "."):
			suite = strings.TrimSuffix(line, ".")
		case strings.HasPrefix(line, "  ") && suite != "":
			cases = append(cases, suite+"."+strings.TrimSpace(line))
		}
	}
	return cases
}

// gtestResult reads the GTest markers. Some original tests exit successfully inside their last
// case; that counts as completed only when every earlier case ended and nothing failed.
func gtestResult(report *runReport, text string) {
	report.Started, report.Completed, report.Failed, report.ExitCompleted = []string{}, []string{}, []string{}, []string{}
	for _, match := range gtestStarted.FindAllStringSubmatch(text, -1) {
		report.Started = append(report.Started, match[1])
	}
	for _, match := range gtestCompleted.FindAllStringSubmatch(text, -1) {
		report.Completed = append(report.Completed, match[2])
		if match[1] == "FAILED" {
			report.Failed = append(report.Failed, match[2])
		}
	}
	started := report.Started
	if report.RC == 0 && len(started) > 0 && !slices.Contains(report.Completed, started[len(started)-1]) &&
		!gtestFailure.MatchString(text) {
		for _, name := range started[:len(started)-1] {
			if !slices.Contains(report.Completed, name) {
				return
			}
		}
		last := started[len(started)-1]
		report.Completed = append(report.Completed, last)
		report.ExitCompleted = append(report.ExitCompleted, last)
	}
}

// monotonic is the time since the run started, which shard deadlines are measured on.
func (r *upstreamRun) monotonic() int64 { return int64(time.Since(r.epoch)) }

// runCLI runs the target once through the host runsc before deadline; a run that misses it is
// stopped and recorded as rc 124.
func (r *upstreamRun) runCLI(target, label string, arguments []string, deadline int64) (runReport, string, error) {
	directory := filepath.Join(r.t.report, "logs", target, label)
	id := "baseline-" + strings.ReplaceAll(target, "_", "-") + "-" + r.id + "-" + label
	bundle := filepath.Join(r.t.report, "bundles", id)
	config := filepath.Join(bundle, "config.json")
	if err := writeJSON(config, r.baseSpec(target, arguments...)); err != nil {
		return runReport{}, "", err
	}
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return runReport{}, "", err
	}
	digest, _ := fileDigest(config)
	relative, _ := filepath.Rel(r.t.report, config)
	command := adb.RunscArgv(r.cli, r.t.serial, "run", "--bundle", bundle, id)
	report := runReport{Label: label, Command: command, ContainerID: id, Config: relative, ConfigSHA256: digest}
	log := filepath.Join(directory, "output.log")
	rc, message := r.execute(command, log, filepath.Join(directory, "stderr.log"), deadline)
	report.RC, report.Error = rc, &message
	if report.RC != 0 {
		cleanup, err := os.Create(filepath.Join(directory, "cleanup.log"))
		if err != nil {
			return runReport{}, "", err
		}
		cleanupRunsc(r.cli, r.t.serial, id, nil, cleanup)
		_ = cleanup.Close()
	}
	text, _ := os.ReadFile(log)
	gtestResult(&report, string(text))
	return report, string(text), writeJSON(filepath.Join(directory, "result.json"), report)
}

func (r *upstreamRun) execute(command []string, stdout, stderr string, deadline int64) (int, *string) {
	failure := func(text string) (int, *string) { return 1, &text }
	if deadline <= r.monotonic() {
		message := "upstream shard deadline exceeded"
		return 124, &message
	}
	out, err := os.Create(stdout)
	if err != nil {
		return failure(err.Error())
	}
	defer func() { _ = out.Close() }()
	errs, err := os.Create(stderr)
	if err != nil {
		return failure(err.Error())
	}
	defer func() { _ = errs.Close() }()
	cli := exec.Command(command[0], command[1:]...)
	cli.Stdout, cli.Stderr = out, errs
	if err := cli.Start(); err != nil {
		return failure(err.Error())
	}
	rc, timedOut := waitUntil(cli, r.epoch.Add(time.Duration(deadline)))
	if timedOut {
		message := "upstream shard deadline exceeded"
		return 124, &message
	}
	return rc, nil
}

// waitUntil waits for a started command until deadline. On timeout it sends SIGTERM, so the CLI
// can run its own reverse/stdio cleanup, and kills it if it has not exited 6 seconds later.
func waitUntil(command *exec.Cmd, deadline time.Time) (rc int, timedOut bool) {
	done := make(chan error, 1)
	go func() { done <- command.Wait() }()
	var err error
	select {
	case err = <-done:
	case <-time.After(time.Until(deadline)):
		_ = command.Process.Signal(syscall.SIGTERM)
		select {
		case err = <-done:
		case <-time.After(6 * time.Second):
			_ = command.Process.Kill()
			err = <-done
		}
		timedOut = true
	}
	var exit *exec.ExitError
	switch {
	case errors.As(err, &exit):
		return exit.ExitCode(), timedOut
	case err != nil:
		return 1, timedOut
	}
	return 0, timedOut
}

// cleanupRunsc best-effort kills and deletes a container after a failed runsc invocation.
func cleanupRunsc(cli, serial, id string, env []string, out io.Writer) {
	for _, operation := range [][]string{{"kill", "--all", id, "9"}, {"delete", id}} {
		argv := adb.RunscArgv(cli, serial, operation...)
		stop := exec.Command(argv[0], argv[1:]...)
		if len(env) > 0 {
			stop.Env = env
		}
		stop.Stdout, stop.Stderr = out, out
		if err := stop.Start(); err == nil {
			waitUntil(stop, time.Now().Add(20*time.Second))
		}
	}
}

// prepare freezes the target's discovered cases and shard membership before scheduling.
func (r *upstreamRun) prepare(target string) (upstreamPlan, error) {
	policy := r.policies[target]
	if r.probe {
		return upstreamPlan{Target: target, Policy: policy, Discovered: []string{},
			Shards: []plannedShard{{Selected: []string{}, Cases: []string{}}}}, nil
	}
	deadline := r.monotonic() + int64(time.Duration(policy.TimeoutSeconds)*time.Second)
	listing, text, err := r.runCLI(target, "discovery", []string{"--gtest_list_tests"}, deadline)
	if err != nil {
		return upstreamPlan{}, err
	}
	if listing.RC != 0 {
		return upstreamPlan{}, fmt.Errorf("%s: enumeration failed with rc %d", target, listing.RC)
	}
	cases := parseCases(text)
	empty := len(cases) == 0 && strings.Contains(text, "This test program does NOT link in any test case.")
	plan := planShards(target, policy, cases, r.filter)
	plan.EmptyCompiled = empty
	if !empty && !slices.ContainsFunc(plan.Shards, func(shard plannedShard) bool { return len(shard.Cases) > 0 }) {
		return upstreamPlan{}, fmt.Errorf("%s: no GTest case matches; it cannot pass", target)
	}
	return plan, writeJSON(filepath.Join(r.t.report, "logs", target, "plan.json"), plan)
}

// runShard runs one shard: a fresh listing, then its cases in one sandbox or one Kernel each,
// all under the shard's upstream deadline.
func (r *upstreamRun) runShard(plan upstreamPlan, shard plannedShard) shardReport {
	started := r.monotonic()
	seconds := plan.Policy.TimeoutSeconds
	deadline := started + int64(time.Duration(seconds)*time.Second)
	prefix := fmt.Sprintf("shard-%d", shard.Index)
	report := shardReport{Index: shard.Index, TimeoutSeconds: seconds,
		Started: time.Duration(started).Seconds(), Deadline: time.Duration(deadline).Seconds(),
		Expected: shard.Cases, Completed: []string{}, Failed: []string{}, Runs: []runReport{}, Errors: []string{}}
	err := r.shardRuns(plan, shard, prefix, deadline, &report)
	if err != nil {
		report.Errors = append(report.Errors, err.Error())
		report.RC = 1
	}
	if r.monotonic() >= deadline && (err != nil || report.RC != 0) {
		report.RC = 124
	}
	report.Missing, report.Unexpected, report.Duplicates = coverage(shard.Cases, report.Completed)
	if len(report.Missing)+len(report.Unexpected)+len(report.Duplicates) > 0 && report.RC == 0 {
		report.RC = 1
	}
	report.ElapsedSeconds = time.Duration(r.monotonic() - started).Seconds()
	if err := writeJSON(filepath.Join(r.t.report, "logs", plan.Target, prefix+".json"), report); err != nil {
		report.Errors = append(report.Errors, err.Error())
		report.RC = max(report.RC, 1)
	}
	return report
}

func (r *upstreamRun) shardRuns(plan upstreamPlan, shard plannedShard, prefix string, deadline int64, report *shardReport) error {
	if !r.probe {
		listing, text, err := r.runCLI(plan.Target, prefix+"-list", []string{"--gtest_list_tests"}, deadline)
		if err != nil {
			return err
		}
		if listing.RC != 0 || !slices.Equal(parseCases(text), plan.Discovered) {
			return fmt.Errorf("shard discovery failed (rc %d) or changed", listing.RC)
		}
	}
	var groups [][]string
	switch {
	case r.probe || plan.EmptyCompiled:
		groups = [][]string{{}}
	case plan.Policy.OneSandbox && len(shard.Cases) > 0:
		groups = [][]string{shard.Cases}
	case !plan.Policy.OneSandbox:
		for _, name := range shard.Cases {
			groups = append(groups, []string{name})
		}
	}
	for position, cases := range groups {
		var arguments []string
		if len(cases) > 0 {
			arguments = []string{"--gtest_filter=" + strings.Join(cases, ":")}
		}
		result, text, err := r.runCLI(plan.Target, fmt.Sprintf("%s-case-%d", prefix, position), arguments, deadline)
		if err != nil {
			return err
		}
		result.Cases = cases
		if plan.EmptyCompiled && !strings.Contains(text, "[==========] Running 0 tests from 0 test suites.") {
			result.RC = max(result.RC, 1)
		}
		report.Runs = append(report.Runs, result)
		report.Completed = append(report.Completed, result.Completed...)
		report.Failed = append(report.Failed, result.Failed...)
		if result.RC != 0 || len(result.Failed) > 0 {
			report.RC = 1
			if result.RC == 124 {
				report.RC = 124
			}
		}
		if r.monotonic() >= deadline {
			report.RC = 124
			break
		}
	}
	return nil
}

// runTargets schedules every shard of the plans on at most jobs concurrent Kernels.
func (r *upstreamRun) runTargets(plans []upstreamPlan) []targetReport {
	type work struct {
		plan  int
		shard plannedShard
	}
	var queue []work
	for i, plan := range plans {
		for _, shard := range plan.Shards {
			queue = append(queue, work{i, shard})
		}
	}
	results := make([]shardReport, len(queue))
	_ = parallel(len(queue), r.jobs, func(i int) error {
		results[i] = r.runShard(plans[queue[i].plan], queue[i].shard)
		return nil
	})
	var reports []targetReport
	offset := 0
	for _, plan := range plans {
		shards := results[offset : offset+len(plan.Shards)]
		offset += len(plan.Shards)
		reports = append(reports, r.finishTarget(plan, shards))
	}
	return reports
}

func (r *upstreamRun) finishTarget(plan upstreamPlan, shards []shardReport) targetReport {
	report := targetReport{Target: plan.Target, Policy: plan.Policy, Shards: shards, EmptyCompiled: &plan.EmptyCompiled,
		Expected: []string{}, Completed: []string{}, Failed: []string{}, Runs: []runReport{}}
	first, last := shards[0].Started, 0.0
	for _, shard := range shards {
		report.Expected = append(report.Expected, shard.Expected...)
		report.Completed = append(report.Completed, shard.Completed...)
		report.Failed = append(report.Failed, shard.Failed...)
		report.Runs = append(report.Runs, shard.Runs...)
		first = min(first, shard.Started)
		last = max(last, shard.Started+shard.ElapsedSeconds)
		switch {
		case shard.RC == 124:
			report.RC = 124
		case shard.RC != 0 && report.RC == 0:
			report.RC = 1
		}
	}
	report.ElapsedSeconds = last - first
	report.Missing, report.Unexpected, report.Duplicates = coverage(report.Expected, report.Completed)
	if len(report.Missing)+len(report.Unexpected)+len(report.Duplicates) > 0 && report.RC == 0 {
		report.RC = 1
	}
	return r.record(report)
}

// record writes the target result and the aggregate of its logs, and prints the verdict.
func (r *upstreamRun) record(report targetReport) targetReport {
	logs := filepath.Join(r.t.report, "logs", report.Target)
	var aggregate []byte
	var all []string
	_ = filepath.WalkDir(logs, func(path string, entry os.DirEntry, err error) error {
		if err == nil && strings.HasSuffix(path, ".log") && entry.Type().IsRegular() {
			all = append(all, path)
		}
		return nil
	})
	sort.Strings(all)
	for _, path := range all {
		text, _ := os.ReadFile(path)
		aggregate = append(aggregate, text...)
	}
	line := "PASS " + report.Target
	if report.RC != 0 {
		line = fmt.Sprintf("FAIL %s rc=%d", report.Target, report.RC)
	}
	err := errors.Join(os.WriteFile(filepath.Join(r.t.report, "logs", report.Target+".log"), aggregate, 0o644),
		writeJSON(filepath.Join(logs, "result.json"), report),
		os.MkdirAll(filepath.Join(r.t.report, "results"), 0o755))
	if err == nil {
		err = os.WriteFile(filepath.Join(r.t.report, "results", report.Target), []byte(line+"\n"), 0o644)
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "%s: %v\n", report.Target, err)
	}
	fmt.Printf("%s (%.2fs)\n", line, report.ElapsedSeconds)
	return report
}
